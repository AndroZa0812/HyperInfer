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
    #[serde(default)]
    pub plan_revision: u64,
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

/// Sanitize untrusted plan text (step content or explanation) for safe
/// single-line terminal rendering.
///
/// Strips ANSI/ECMA-48 escape sequences (CSI, OSC, DCS/SOS/PM/APC, and 2-byte
/// ESC sequences), collapses CR/LF/TAB into single spaces, and removes all
/// remaining C0/C1/DEL control characters.
pub fn sanitize_terminal_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL (\x07) or ST (ESC \)
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // DCS / SOS / PM / APC: ESC P/X/^/_ ... ST (ESC \)
                Some('P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // Intermediate bytes 0x20..=0x2F followed by final byte 0x30..=0x7E
                Some(next) if (' '..='/').contains(&next) => {
                    chars.next();
                    for f in chars.by_ref() {
                        if ('0'..='~').contains(&f) {
                            break;
                        }
                    }
                }
                // Single-byte Fe/Fp/Fs escape sequence
                Some(next) if ('0'..='~').contains(&next) => {
                    chars.next();
                }
                _ => {}
            },
            // 8-bit C1 CSI (0x9B)
            '\u{009b}' => {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            // 8-bit C1 OSC (0x9D)
            '\u{009d}' => {
                while let Some(next) = chars.next() {
                    if next == '\x07' || next == '\u{009c}' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            '\r' | '\n' | '\t' => {
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            other if other.is_control() => {}
            other => out.push(other),
        }
    }
    if out.ends_with(' ') && !s.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_terminal_text_neutralizes_ansi_and_newlines() {
        assert_eq!(
            sanitize_terminal_text("\x1b[31mDanger\x1b[0m\nNext line\r\nThird"),
            "Danger Next line Third"
        );
        assert_eq!(
            sanitize_terminal_text("\x1b]0;pwned title\x07Safe step\x00\x07\x7f"),
            "Safe step"
        );
        assert_eq!(
            sanitize_terminal_text("Normal step content (v1.2)"),
            "Normal step content (v1.2)"
        );
    }
}
