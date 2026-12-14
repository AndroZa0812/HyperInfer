use super::{
    ParkedApproval, PersistedSession, SessionError, SessionStatus, SessionStepRecord, SessionStore,
};
use chrono::Utc;
use hyperinfer_core::{ChatMessage, ToolCall};
use tempfile::TempDir;

use crate::{Agent, AgentConfig, ApprovalMode, ChatBackend, ChatStream, ToolContext, ToolRegistry};
use futures::stream;
use hyperinfer_core::{ChatChunk, ChatRequest, ChatResponse, HyperInferError};
use std::sync::{Arc, Mutex};

fn make_test_session(id: &str, workspace: &str) -> PersistedSession {
    let now = Utc::now();
    PersistedSession {
        id: id.to_string(),
        title: format!("Test session {}", id),
        model: "test-model".to_string(),
        workspace: workspace.to_string(),
        status: SessionStatus::Active,
        pending_approval: None,
        ui_state_json: None,
        created_at: now,
        updated_at: now,
    }
}

fn make_test_step(session_id: &str, index: usize) -> SessionStepRecord {
    SessionStepRecord {
        session_id: session_id.to_string(),
        step_index: index,
        messages: vec![ChatMessage::user(format!("Step {} message", index))],
        tool_results: vec![],
        token_usage: None,
        pending_approval: None,
        git_snapshot_ref: None,
        created_at: Utc::now(),
    }
}

fn make_test_approval(id: &str) -> ParkedApproval {
    ParkedApproval {
        approval_id: id.to_string(),
        tool_call: ToolCall {
            id: format!("call_{}", id),
            name: "write_file".to_string(),
            arguments: r#"{"path":"test.txt","content":"hello"}"#.to_string(),
        },
        reason: "Test approval".to_string(),
        step_index: 0,
        preview: "Write test.txt".to_string(),
        diff: None,
        file_path: Some("test.txt".to_string()),
        parked_at: Utc::now(),
    }
}

#[test]
fn test_wal_mode_enabled() {
    let tmp = std::env::temp_dir().join(format!("hypercode_wal_test_{}.db", std::process::id()));
    let path = tmp.to_string_lossy().to_string();
    let store = SessionStore::open(&path).unwrap();
    let conn = store.lock_conn().unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(conn);
    drop(store);
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn test_crud_operations() {
    let store = SessionStore::in_memory().unwrap();

    // Create
    let session = make_test_session("sess-1", "/workspace");
    store.upsert_session(&session).unwrap();

    // Read
    let fetched = store.get_session("sess-1").unwrap();
    assert!(fetched.is_some());
    assert_eq!(fetched.unwrap().title, "Test session sess-1");

    // Update status
    store
        .update_status("sess-1", SessionStatus::Completed)
        .unwrap();
    let updated = store.get_session("sess-1").unwrap().unwrap();
    assert_eq!(updated.status, SessionStatus::Completed);

    // Update title
    store.update_title("sess-1", "Updated title").unwrap();
    let retitled = store.get_session("sess-1").unwrap().unwrap();
    assert_eq!(retitled.title, "Updated title");

    // Delete
    let deleted = store.delete_session("sess-1").unwrap();
    assert!(deleted);
    assert!(store.get_session("sess-1").unwrap().is_none());
}

#[test]
fn test_append_only_steps() {
    let store = SessionStore::in_memory().unwrap();
    let session = make_test_session("sess-steps", "/workspace");
    store.upsert_session(&session).unwrap();

    // Append steps
    let step1 = make_test_step("sess-steps", 0);
    store.append_step(&step1).unwrap();

    let step2 = make_test_step("sess-steps", 1);
    store.append_step(&step2).unwrap();

    // List steps
    let steps = store.list_steps("sess-steps").unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].step_index, 0);
    assert_eq!(steps[1].step_index, 1);

    // Latest step
    let latest = store.latest_step("sess-steps").unwrap();
    assert!(latest.is_some());
    assert_eq!(latest.unwrap().step_index, 1);
}

#[test]
fn test_approval_parking_survives_restart() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("sessions.db");

    // First store instance: park approval
    {
        let store = SessionStore::open(&db_path).unwrap();
        let session = make_test_session("sess-park", "/workspace");
        store.upsert_session(&session).unwrap();

        let approval = make_test_approval("appr-1");
        store.park_approval("sess-park", &approval).unwrap();

        // Verify parked
        let parked = store.get_session("sess-park").unwrap().unwrap();
        assert_eq!(parked.status, SessionStatus::ParkedApproval);
        assert!(parked.pending_approval.is_some());
    }
    // Store dropped, simulating process exit

    // Second store instance: reopen and verify approval still parked
    {
        let store = SessionStore::open(&db_path).unwrap();
        let session = store.get_session("sess-park").unwrap().unwrap();
        assert_eq!(session.status, SessionStatus::ParkedApproval);
        let approval = session.pending_approval.unwrap();
        assert_eq!(approval.approval_id, "appr-1");
        assert_eq!(approval.tool_call.name, "write_file");

        // Resolve the approval
        let resolved = store
            .resolve_parked_approval("sess-park", "appr-1")
            .unwrap();
        assert!(resolved.is_some());

        // Verify status changed back to active
        let after = store.get_session("sess-park").unwrap().unwrap();
        assert_eq!(after.status, SessionStatus::Active);
        assert!(after.pending_approval.is_none());
    }
}

#[test]
fn test_find_by_prefix_exact() {
    let store = SessionStore::in_memory().unwrap();
    let s1 = make_test_session("abc-123", "/workspace");
    let s2 = make_test_session("def-456", "/workspace");
    store.upsert_session(&s1).unwrap();
    store.upsert_session(&s2).unwrap();

    let found = store.find_by_prefix("abc-123", None).unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().id, "abc-123");
}

#[test]
fn test_find_by_prefix_unique() {
    let store = SessionStore::in_memory().unwrap();
    let s1 = make_test_session("unique-123", "/workspace");
    let s2 = make_test_session("other-456", "/workspace");
    store.upsert_session(&s1).unwrap();
    store.upsert_session(&s2).unwrap();

    let found = store.find_by_prefix("unique", None).unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().id, "unique-123");
}

#[test]
fn test_find_by_prefix_ambiguous() {
    let store = SessionStore::in_memory().unwrap();
    let s1 = make_test_session("shared-123", "/workspace");
    let s2 = make_test_session("shared-456", "/workspace");
    store.upsert_session(&s1).unwrap();
    store.upsert_session(&s2).unwrap();

    let result = store.find_by_prefix("shared", None);
    assert!(result.is_err());
    match result.unwrap_err() {
        SessionError::AmbiguousPrefix(prefix, count) => {
            assert_eq!(prefix, "shared");
            assert_eq!(count, 2);
        }
        other => panic!("Expected AmbiguousPrefix, got {:?}", other),
    }
}

#[test]
fn test_find_latest() {
    let store = SessionStore::in_memory().unwrap();
    let s1 = make_test_session("old-session", "/workspace");
    store.upsert_session(&s1).unwrap();

    // Small delay to ensure different timestamps
    std::thread::sleep(std::time::Duration::from_millis(10));

    let s2 = make_test_session("new-session", "/workspace");
    store.upsert_session(&s2).unwrap();

    let latest = store.find_by_prefix("latest", None).unwrap();
    assert!(latest.is_some());
    assert_eq!(latest.unwrap().id, "new-session");
}

#[test]
fn test_workspace_filtering() {
    let store = SessionStore::in_memory().unwrap();
    let s1 = make_test_session("ws1-session", "/workspace1");
    let s2 = make_test_session("ws2-session", "/workspace2");
    store.upsert_session(&s1).unwrap();
    store.upsert_session(&s2).unwrap();

    let found = store.find_by_prefix("ws1", Some("/workspace1")).unwrap();
    assert!(found.is_some());
    assert_eq!(found.unwrap().id, "ws1-session");

    let found2 = store.find_by_prefix("ws2", Some("/workspace2")).unwrap();
    assert!(found2.is_some());
    assert_eq!(found2.unwrap().id, "ws2-session");
}

#[test]
fn test_list_sessions_newest_first() {
    let store = SessionStore::in_memory().unwrap();
    let s1 = make_test_session("first", "/workspace");
    store.upsert_session(&s1).unwrap();

    std::thread::sleep(std::time::Duration::from_millis(10));

    let s2 = make_test_session("second", "/workspace");
    store.upsert_session(&s2).unwrap();

    std::thread::sleep(std::time::Duration::from_millis(10));

    let s3 = make_test_session("third", "/workspace");
    store.upsert_session(&s3).unwrap();

    let listed = store.list_sessions(None, None).unwrap();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0].id, "third");
    assert_eq!(listed[1].id, "second");
    assert_eq!(listed[2].id, "first");
}

#[test]
fn test_list_sessions_limit() {
    let store = SessionStore::in_memory().unwrap();
    for i in 0..5 {
        let s = make_test_session(&format!("sess-{}", i), "/workspace");
        store.upsert_session(&s).unwrap();
    }

    let listed = store.list_sessions(None, Some(2)).unwrap();
    assert_eq!(listed.len(), 2);
}

#[test]
fn test_clear_parked_approval() {
    let store = SessionStore::in_memory().unwrap();
    let session = make_test_session("sess-clear", "/workspace");
    store.upsert_session(&session).unwrap();

    let approval = make_test_approval("appr-clear");
    store.park_approval("sess-clear", &approval).unwrap();

    store
        .clear_parked_approval("sess-clear", SessionStatus::Active)
        .unwrap();

    let cleared = store.get_session("sess-clear").unwrap().unwrap();
    assert_eq!(cleared.status, SessionStatus::Active);
    assert!(cleared.pending_approval.is_none());
}

#[tokio::test]
async fn test_agent_crash_and_resume_from_step_n() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("sessions.db");
    let sid = "crash-resume-test";

    // Scripted backend #1: call 1 returns tool call, call 2 crashes
    let call_count = Arc::new(Mutex::new(0));
    let backend1 = Arc::new(MockCrashBackend {
        call_count: call_count.clone(),
    });

    let config = AgentConfig {
        model: "test-model".to_string(),
        max_steps: 5,
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };

    let tool_ctx = ToolContext::new(tmp.path().to_path_buf());
    let registry = ToolRegistry::new();
    let agent1 = Agent::new(config, backend1, registry, tool_ctx);

    let store = SessionStore::open(&db_path).unwrap();
    let mut agent1 = agent1.with_session_store(Arc::new(store), sid);

    // Run turn - should crash on call 2
    let result = agent1
        .run_turn_with_cancel("list files", tokio_util::sync::CancellationToken::new())
        .await;
    assert!(result.is_err());

    // Verify step was persisted
    let store = SessionStore::open(&db_path).unwrap();
    let step = store.latest_step(sid).unwrap().unwrap();
    assert_eq!(step.step_index, 1);

    let session = store.get_session(sid).unwrap().unwrap();
    assert_eq!(session.status, SessionStatus::Failed);

    // Reopen store and create fresh agent with backend #2
    let store2 = SessionStore::open(&db_path).unwrap();
    let backend2 = Arc::new(MockResumeBackend);
    let config2 = AgentConfig {
        model: "test-model".to_string(),
        max_steps: 5,
        approval_mode: ApprovalMode::AutoApprove,
        ..Default::default()
    };
    let tool_ctx2 = ToolContext::new(tmp.path().to_path_buf());
    let registry2 = ToolRegistry::new();
    let mut agent2 = Agent::new(config2, backend2, registry2, tool_ctx2);

    // Resume from store
    let restored_step = agent2.resume_from_store(&store2, sid).unwrap();
    assert_eq!(restored_step, 1);

    let mut agent2 = agent2.with_session_store(Arc::new(store2.clone()), sid);

    // Resume turn
    let outcome = agent2
        .resume_turn_with_cancel(tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.final_response, "Resumed cleanly!");

    // Verify step 2 was persisted
    let step2 = store2.latest_step(sid).unwrap().unwrap();
    assert_eq!(step2.step_index, 2);

    let session2 = store2.get_session(sid).unwrap().unwrap();
    assert_eq!(session2.status, SessionStatus::Completed);
}

struct MockCrashBackend {
    call_count: Arc<Mutex<usize>>,
}

#[async_trait::async_trait]
impl ChatBackend for MockCrashBackend {
    async fn chat(&self, _key: &str, _req: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        let mut count = self.call_count.lock().unwrap();
        *count += 1;
        if *count == 1 {
            // Return a tool call
            Ok(ChatResponse {
                id: "resp1".to_string(),
                model: "test-model".to_string(),
                choices: vec![hyperinfer_core::Choice {
                    index: 0,
                    message: hyperinfer_core::ChatMessage {
                        role: hyperinfer_core::MessageRole::Assistant,
                        content: String::new(),
                        tool_calls: Some(vec![ToolCall {
                            id: "call_1".to_string(),
                            name: "list_files".to_string(),
                            arguments: "{}".to_string(),
                        }]),
                        tool_call_id: None,
                        name: None,
                        content_parts: None,
                    },
                    finish_reason: Some("tool_calls".to_string()),
                }],
                usage: hyperinfer_core::Usage::default(),
            })
        } else {
            // Crash on second call
            Err(HyperInferError::Config(std::io::Error::other(
                "simulated timeout",
            )))
        }
    }

    async fn chat_stream(
        &self,
        _key: &str,
        _req: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        let mut count = self.call_count.lock().unwrap();
        *count += 1;
        if *count == 1 {
            // Return a tool call via stream
            let chunk = ChatChunk {
                id: "stream1".to_string(),
                model: "test-model".to_string(),
                delta: String::new(),
                finish_reason: Some("tool_calls".to_string()),
                usage: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".to_string(),
                    name: "list_files".to_string(),
                    arguments: "{}".to_string(),
                }]),
            };
            Ok(Box::pin(stream::once(async move { Ok(chunk) })))
        } else {
            // Crash on second call
            Err(HyperInferError::Config(std::io::Error::other(
                "simulated timeout",
            )))
        }
    }
}

struct MockResumeBackend;

#[async_trait::async_trait]
impl ChatBackend for MockResumeBackend {
    async fn chat(&self, _key: &str, _req: ChatRequest) -> Result<ChatResponse, HyperInferError> {
        Ok(ChatResponse {
            id: "resp2".to_string(),
            model: "test-model".to_string(),
            choices: vec![hyperinfer_core::Choice {
                index: 0,
                message: hyperinfer_core::ChatMessage {
                    role: hyperinfer_core::MessageRole::Assistant,
                    content: "Resumed cleanly!".to_string(),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                    content_parts: None,
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: hyperinfer_core::Usage::default(),
        })
    }

    async fn chat_stream(
        &self,
        _key: &str,
        _req: ChatRequest,
    ) -> Result<ChatStream, HyperInferError> {
        let chunk = ChatChunk {
            id: "stream2".to_string(),
            model: "test-model".to_string(),
            delta: "Resumed cleanly!".to_string(),
            finish_reason: Some("stop".to_string()),
            usage: None,
            tool_calls: None,
        };
        Ok(Box::pin(stream::once(async move { Ok(chunk) })))
    }
}

#[test]
fn test_update_ui_state_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("test_ui_state.db");
    let store = SessionStore::open(&path).unwrap();

    let session = make_test_session("ui-state-test", "/tmp/ws");
    store.upsert_session(&session).unwrap();

    // Update ui_state
    let json = r#"{"approval_mode":"smart"}"#;
    store.update_ui_state("ui-state-test", json).unwrap();

    // Read back
    let loaded = store.get_session("ui-state-test").unwrap().unwrap();
    assert_eq!(loaded.ui_state_json, Some(json.to_string()));

    // Update again
    let json2 = r#"{"approval_mode":"plan"}"#;
    store.update_ui_state("ui-state-test", json2).unwrap();
    let loaded2 = store.get_session("ui-state-test").unwrap().unwrap();
    assert_eq!(loaded2.ui_state_json, Some(json2.to_string()));
}

#[test]
fn test_list_workspace_sessions() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("test_list_ws.db");
    let store = SessionStore::open(&path).unwrap();

    // Insert sessions for two workspaces with distinct timestamps
    let now = Utc::now();
    let older = now - chrono::Duration::seconds(60);
    let s1 = PersistedSession {
        id: "ws1-a".to_string(),
        title: "Older session".to_string(),
        model: "test-model".to_string(),
        workspace: "/tmp/ws1".to_string(),
        status: SessionStatus::Active,
        pending_approval: None,
        ui_state_json: None,
        created_at: older,
        updated_at: older,
    };
    store.upsert_session(&s1).unwrap();

    let s2 = PersistedSession {
        id: "ws1-b".to_string(),
        title: "Newer session".to_string(),
        model: "test-model".to_string(),
        workspace: "/tmp/ws1".to_string(),
        status: SessionStatus::Active,
        pending_approval: None,
        ui_state_json: None,
        created_at: now,
        updated_at: now,
    };
    store.upsert_session(&s2).unwrap();

    let s3 = make_test_session("ws2-a", "/tmp/ws2");
    store.upsert_session(&s3).unwrap();

    // List ws1 - should get 2 sessions, newest first (ORDER BY updated_at DESC)
    let ws1_sessions = store.list_workspace_sessions("/tmp/ws1", 10).unwrap();
    assert_eq!(ws1_sessions.len(), 2);
    assert!(ws1_sessions.iter().all(|s| s.workspace == "/tmp/ws1"));
    assert_eq!(ws1_sessions[0].id, "ws1-b", "newer session should be first");
    assert_eq!(
        ws1_sessions[1].id, "ws1-a",
        "older session should be second"
    );

    // List ws2 - should get 1 session
    let ws2_sessions = store.list_workspace_sessions("/tmp/ws2", 10).unwrap();
    assert_eq!(ws2_sessions.len(), 1);
    assert_eq!(ws2_sessions[0].id, "ws2-a");

    // Limit test
    let limited = store.list_workspace_sessions("/tmp/ws1", 1).unwrap();
    assert_eq!(limited.len(), 1);

    // Empty workspace
    let empty = store.list_workspace_sessions("/tmp/ws3", 10).unwrap();
    assert_eq!(empty.len(), 0);
}
