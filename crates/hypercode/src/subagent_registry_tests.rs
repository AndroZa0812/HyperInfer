use super::*;

fn make_profile() -> SubagentProfile {
    SubagentProfile::Explore
}

#[test]
fn register_and_list() {
    let mut reg = SubagentRegistry::new();
    reg.register(
        "child-1".into(),
        "Tester".into(),
        make_profile(),
        "gpt-4".into(),
        "inherit".into(),
    );
    let list = reg.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "child-1");
    assert_eq!(list[0].status, SubagentStatus::Running);
}

#[test]
fn record_transcript_items() {
    let mut reg = SubagentRegistry::new();
    reg.register(
        "child-1".into(),
        "Tester".into(),
        make_profile(),
        "gpt-4".into(),
        "inherit".into(),
    );
    reg.record_prompt("child-1", "Do the thing".into());
    reg.record_assistant_text("child-1", "Starting...".into());
    reg.record_tool_start(
        "child-1",
        "tc-1".into(),
        "read_file".into(),
        "foo.txt".into(),
    );
    reg.record_tool_done("child-1", "tc-1", Some("file contents".into()), false);
    reg.record_assistant_text("child-1", " Done.".into());
    reg.complete("child-1", 3, false);

    let entry = reg.get("child-1").unwrap();
    assert_eq!(entry.transcript.len(), 4);
    assert!(matches!(
        &entry.transcript[0],
        SubagentTranscriptItem::Prompt { .. }
    ));
    assert!(matches!(
        &entry.transcript[1],
        SubagentTranscriptItem::AssistantText { .. }
    ));
    assert!(matches!(
        &entry.transcript[2],
        SubagentTranscriptItem::ToolCall { .. }
    ));
    assert!(matches!(
        &entry.transcript[3],
        SubagentTranscriptItem::AssistantText { .. }
    ));
    assert!(matches!(
        entry.status,
        SubagentStatus::Completed {
            steps: 3,
            is_error: false
        }
    ));
}

#[test]
fn assistant_text_coalesces() {
    let mut reg = SubagentRegistry::new();
    reg.register(
        "child-1".into(),
        "Tester".into(),
        make_profile(),
        "gpt-4".into(),
        "inherit".into(),
    );
    reg.record_assistant_text("child-1", "Hello ".into());
    reg.record_assistant_text("child-1", "World".into());
    let entry = reg.get("child-1").unwrap();
    assert_eq!(entry.transcript.len(), 1);
    if let SubagentTranscriptItem::AssistantText { text } = &entry.transcript[0] {
        assert_eq!(text, "Hello World");
    } else {
        panic!("expected AssistantText");
    }
}

#[test]
fn tool_output_capped() {
    let big = "x".repeat(20000);
    let capped = cap_output(Some(big)).expect("expected capped output");
    assert!(
        capped.len() <= 16 * 1024,
        "len {} exceeded 16 KiB",
        capped.len()
    );
    assert!(capped.contains("[truncated "));
}

#[test]
fn evict_completed_keeps_running() {
    let mut reg = SubagentRegistry::new();
    for i in 0..55 {
        let id = format!("child-{}", i);
        reg.register(
            id.clone(),
            "T".into(),
            make_profile(),
            "m".into(),
            "i".into(),
        );
        if i < 50 {
            reg.complete(&id, 1, false);
        }
    }
    assert_eq!(reg.running_count(), 5);
    assert!(reg.list().len() <= 55);
}

#[test]
fn cancel_marks_entry_cancelled() {
    let mut reg = SubagentRegistry::new();
    reg.register(
        "child-1".into(),
        "T".into(),
        make_profile(),
        "m".into(),
        "i".into(),
    );
    reg.cancel("child-1");
    let entry = reg.get("child-1").unwrap();
    assert!(matches!(entry.status, SubagentStatus::Cancelled));
    assert!(entry.completed_at_ms.is_some());
}

#[test]
fn evict_completed_removes_oldest() {
    let mut reg = SubagentRegistry::new();
    for i in 0..55 {
        let id = format!("child-{}", i);
        reg.register(
            id.clone(),
            "T".into(),
            make_profile(),
            "m".into(),
            "i".into(),
        );
        if i < 50 {
            reg.complete(&id, 1, false);
        }
    }
    // 50 completed + 5 running = 55 total; evict should remove 0
    assert_eq!(reg.list().len(), 55);
    // Complete one more running entry -> 51 completed, should evict 1 oldest
    reg.complete("child-50", 1, false);
    assert_eq!(reg.list().len(), 54);
    // child-0 (oldest completed) should be gone
    assert!(reg.get("child-0").is_none());
    // child-54 (running) should still be there
    assert!(reg.get("child-54").is_some());
}

#[test]
fn cancel_subagent_triggers_token_and_marks_cancelled() {
    let mut reg = SubagentRegistry::new();
    reg.register(
        "child-1".into(),
        "T".into(),
        make_profile(),
        "m".into(),
        "i".into(),
    );
    let token = tokio_util::sync::CancellationToken::new();
    reg.register_cancel_token("child-1", token.clone());

    let cancelled = reg.cancel_subagent("child-1");
    assert!(cancelled);
    assert!(token.is_cancelled());

    let entry = reg.get("child-1").unwrap();
    assert!(matches!(entry.status, SubagentStatus::Cancelled));
}

#[test]
fn cancel_subagent_not_found_returns_false() {
    let mut reg = SubagentRegistry::new();
    let cancelled = reg.cancel_subagent("nonexistent");
    assert!(!cancelled);
}

#[test]
fn cancel_all_running_cancels_all() {
    let mut reg = SubagentRegistry::new();
    for i in 0..3 {
        let id = format!("child-{}", i);
        reg.register(
            id.clone(),
            "T".into(),
            make_profile(),
            "m".into(),
            "i".into(),
        );
        let token = tokio_util::sync::CancellationToken::new();
        reg.register_cancel_token(&id, token);
    }

    let count = reg.cancel_all_running();
    assert_eq!(count, 3);

    for i in 0..3 {
        let id = format!("child-{}", i);
        let entry = reg.get(&id).unwrap();
        assert!(matches!(entry.status, SubagentStatus::Cancelled));
    }
}
