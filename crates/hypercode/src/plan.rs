//! Plan state shared between the agent, tools, and ACP clients.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStepStatus {
    Pending,
    InProgress,
    Completed,
    Skipped,
    Failed,
}

impl PlanStepStatus {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "skipped" => Some(Self::Skipped),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }

    pub fn acp_status(&self) -> &'static str {
        match self {
            Self::Pending | Self::Failed => "pending",
            Self::InProgress => "in_progress",
            Self::Completed | Self::Skipped => "completed",
        }
    }

    pub fn icon(&self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[▶]",
            Self::Completed => "[✓]",
            Self::Skipped => "[-]",
            Self::Failed => "[✗]",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPriority {
    High,
    #[default]
    Medium,
    Low,
}

impl PlanPriority {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub content: String,
    pub status: PlanStepStatus,
    #[serde(default)]
    pub priority: PlanPriority,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    pub steps: Vec<PlanStep>,
}

impl PlanState {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn completed_count(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.status == PlanStepStatus::Completed)
            .count()
    }

    pub fn total_count(&self) -> usize {
        self.steps.len()
    }

    pub fn to_acp_entries(&self) -> Vec<serde_json::Value> {
        self.steps
            .iter()
            .map(|s| {
                serde_json::json!({
                    "content": s.content,
                    "priority": s.priority.as_str(),
                    "status": s.status.acp_status(),
                })
            })
            .collect()
    }

    pub fn format_for_execution_prompt(&self) -> String {
        let mut out = String::from("Execute the following plan:\n");
        if let Some(explanation) = self.explanation.as_deref().filter(|e| !e.trim().is_empty()) {
            out.push_str(&format!("{explanation}\n\n"));
        }
        for (i, step) in self.steps.iter().enumerate() {
            out.push_str(&format!(
                "{}. {} [{}] ({}) {}\n",
                i + 1,
                step.status.icon(),
                step.status.as_str(),
                step.priority.as_str(),
                step.content
            ));
        }
        out.push_str(
            "\nExecute pending and in-progress steps in order. As each step progresses, \
             update the plan via `update_plan` (mark it in_progress when starting and \
             completed when done, or failed/skipped if applicable).",
        );
        out
    }
}

pub type PlanUpdateCallback = std::sync::Arc<dyn Fn(&PlanState) + Send + Sync>;
