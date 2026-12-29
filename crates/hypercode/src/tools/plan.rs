use crate::plan::{PlanPriority, PlanState, PlanStep, PlanStepStatus};
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use serde_json::{json, Value};

pub struct UpdatePlanTool;

#[async_trait]
impl Tool for UpdatePlanTool {
    fn name(&self) -> &str {
        "update_plan"
    }

    fn requires_approval(&self) -> bool {
        false
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "update_plan".to_string(),
            description: "Replace the current execution plan checklist (1-20 steps).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "explanation": {
                        "type": "string",
                        "description": "Optional explanation for the plan update."
                    },
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 20,
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed", "skipped", "failed"]
                                },
                                "priority": {
                                    "type": "string",
                                    "enum": ["high", "medium", "low"]
                                }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["steps"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolOutput {
        let explanation = match args.get("explanation") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            Some(_) => {
                return ToolOutput::error("explanation must be a string".to_string());
            }
        };

        let Some(Value::Array(items)) = args.get("steps") else {
            return ToolOutput::error("steps is required and must be an array".to_string());
        };
        if items.is_empty() || items.len() > 20 {
            return ToolOutput::error("steps must contain between 1 and 20 items".to_string());
        }

        let mut steps = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let Value::Object(obj) = item else {
                return ToolOutput::error(format!("steps[{i}] must be an object"));
            };

            let content = match obj.get("content") {
                Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                _ => {
                    return ToolOutput::error(format!(
                        "steps[{i}].content is required and must be a non-empty string"
                    ));
                }
            };

            let status = match obj.get("status") {
                Some(Value::String(s)) => match PlanStepStatus::parse_str(s) {
                    Some(status) => status,
                    None => {
                        return ToolOutput::error(format!("steps[{i}].status is invalid: {s}"));
                    }
                },
                _ => {
                    return ToolOutput::error(format!(
                        "steps[{i}].status is required and must be a string"
                    ));
                }
            };

            let priority = match obj.get("priority") {
                None | Some(Value::Null) => PlanPriority::Medium,
                Some(Value::String(s)) => match PlanPriority::parse_str(s) {
                    Some(priority) => priority,
                    None => {
                        return ToolOutput::error(format!("steps[{i}].priority is invalid: {s}"));
                    }
                },
                Some(_) => {
                    return ToolOutput::error(format!("steps[{i}].priority must be a string"));
                }
            };

            steps.push(PlanStep {
                content,
                status,
                priority,
            });
        }

        let state = {
            let mut guard = ctx.plan_state.lock().unwrap_or_else(|p| p.into_inner());
            let next_revision = guard
                .as_ref()
                .map(|p| p.plan_revision)
                .unwrap_or(0)
                .saturating_add(1);
            let next_state = PlanState {
                explanation,
                steps,
                plan_revision: next_revision,
            };
            *guard = Some(next_state.clone());
            next_state
        };
        if let Some(cb) = &ctx.on_plan_updated {
            cb(&state);
        }
        ToolOutput::success(format!(
            "Plan updated ({}/{} completed).",
            state.completed_count(),
            state.total_count()
        ))
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
