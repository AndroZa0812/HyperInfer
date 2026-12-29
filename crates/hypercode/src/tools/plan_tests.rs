use super::UpdatePlanTool;
use crate::plan::{PlanPriority, PlanState, PlanStep, PlanStepStatus};
use crate::tool::{Tool, ToolContext};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

#[tokio::test]
async fn test_update_plan_valid_and_callback() {
    let tmp = TempDir::new().unwrap();
    let captured: Arc<Mutex<Option<PlanState>>> = Arc::new(Mutex::new(None));
    let captured_cb = captured.clone();
    let ctx = ToolContext::new(tmp.path()).with_on_plan_updated(Arc::new(move |plan| {
        *captured_cb.lock().unwrap() = Some(plan.clone());
    }));

    let tool = UpdatePlanTool;
    assert_eq!(tool.name(), "update_plan");
    assert!(!tool.requires_approval());

    let out = tool
        .execute(
            json!({
                "explanation": "Initial plan",
                "steps": [
                    { "content": "Inspect codebase", "status": "completed", "priority": "high" },
                    { "content": "Implement tool", "status": "in_progress" },
                    { "content": "Run tests", "status": "pending", "priority": "low" }
                ]
            }),
            &ctx,
        )
        .await;

    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("1/3"));

    let stored = ctx.plan_state.lock().unwrap().clone().expect("stored plan");
    assert_eq!(stored.explanation.as_deref(), Some("Initial plan"));
    assert_eq!(stored.steps.len(), 3);
    assert_eq!(stored.steps[0].priority, PlanPriority::High);
    assert_eq!(stored.steps[1].priority, PlanPriority::Medium);
    assert_eq!(stored.steps[2].priority, PlanPriority::Low);

    let cb_plan = captured.lock().unwrap().clone().expect("callback fired");
    assert_eq!(cb_plan, stored);
}

#[tokio::test]
async fn test_update_plan_replaces_existing_plan() {
    let tmp = TempDir::new().unwrap();
    let ctx = ToolContext::new(tmp.path());
    let tool = UpdatePlanTool;

    let first = tool
        .execute(
            json!({
                "steps": [
                    { "content": "Old step 1", "status": "pending" },
                    { "content": "Old step 2", "status": "pending" }
                ]
            }),
            &ctx,
        )
        .await;
    assert!(!first.is_error);

    let second = tool
        .execute(
            json!({
                "steps": [
                    { "content": "New single step", "status": "completed" }
                ]
            }),
            &ctx,
        )
        .await;
    assert!(!second.is_error);
    let stored = ctx.plan_state.lock().unwrap().clone().unwrap();
    assert_eq!(stored.steps.len(), 1);
    assert_eq!(stored.steps[0].content, "New single step");
    assert_eq!(stored.steps[0].status, PlanStepStatus::Completed);
}

#[tokio::test]
async fn test_update_plan_rejects_empty_and_too_many_steps() {
    let tmp = TempDir::new().unwrap();
    let ctx = ToolContext::new(tmp.path());
    let tool = UpdatePlanTool;

    let empty = tool.execute(json!({ "steps": [] }), &ctx).await;
    assert!(empty.is_error);

    let too_many: Vec<_> = (1..=21)
        .map(|i| json!({ "content": format!("Step {i}"), "status": "pending" }))
        .collect();
    let overflow = tool.execute(json!({ "steps": too_many }), &ctx).await;
    assert!(overflow.is_error);
    assert!(ctx.plan_state.lock().unwrap().is_none());
}

#[tokio::test]
async fn test_update_plan_rejects_invalid_fields() {
    let tmp = TempDir::new().unwrap();
    let ctx = ToolContext::new(tmp.path());
    let tool = UpdatePlanTool;

    let blank = tool
        .execute(
            json!({ "steps": [{ "content": "   ", "status": "pending" }] }),
            &ctx,
        )
        .await;
    assert!(blank.is_error);

    let bad_status = tool
        .execute(
            json!({ "steps": [{ "content": "Do work", "status": "unknown" }] }),
            &ctx,
        )
        .await;
    assert!(bad_status.is_error);

    let bad_priority = tool
        .execute(
            json!({ "steps": [{ "content": "Do work", "status": "pending", "priority": "urgent" }] }),
            &ctx,
        )
        .await;
    assert!(bad_priority.is_error);

    let bad_expl = tool
        .execute(
            json!({ "explanation": 123, "steps": [{ "content": "Do work", "status": "pending" }] }),
            &ctx,
        )
        .await;
    assert!(bad_expl.is_error);
}

#[test]
fn test_plan_state_acp_entries_mapping() {
    let plan = PlanState {
        explanation: None,
        steps: vec![
            PlanStep {
                content: "A".to_string(),
                status: PlanStepStatus::Skipped,
                priority: PlanPriority::Low,
            },
            PlanStep {
                content: "B".to_string(),
                status: PlanStepStatus::Failed,
                priority: PlanPriority::High,
            },
            PlanStep {
                content: "C".to_string(),
                status: PlanStepStatus::InProgress,
                priority: PlanPriority::Medium,
            },
        ],
        plan_revision: 1,
    };
    assert_eq!(
        plan.to_acp_entries(),
        vec![
            json!({ "content": "A", "priority": "low", "status": "completed" }),
            json!({ "content": "B", "priority": "high", "status": "pending" }),
            json!({ "content": "C", "priority": "medium", "status": "in_progress" }),
        ]
    );
}

#[tokio::test]
async fn test_update_plan_increments_plan_revision_monotonically() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(tmp.path());
    let tool = UpdatePlanTool;

    let out1 = tool
        .execute(
            json!({
                "steps": [{ "content": "First", "status": "pending" }]
            }),
            &ctx,
        )
        .await;
    assert!(!out1.is_error);
    let rev1 = ctx
        .plan_state
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .plan_revision;
    assert_eq!(rev1, 1);

    let out2 = tool
        .execute(
            json!({
                "steps": [{ "content": "First", "status": "completed" }]
            }),
            &ctx,
        )
        .await;
    assert!(!out2.is_error);
    let rev2 = ctx
        .plan_state
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .plan_revision;
    assert_eq!(rev2, 2);
}
