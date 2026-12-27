//! TUI subagent sidebar and drill-in inspector rendering.
//!
//! Provides state management for the subagent panel (toggled with Ctrl+B)
//! and pure rendering helpers for the sidebar list and per-subagent
//! transcript inspector.

use crate::subagent_registry::{SubagentEntry, SubagentStatus, SubagentTranscriptItem};
use crate::tui::{str_display_width, truncate_to_width};

/// State for the subagent sidebar/inspector panel.
#[derive(Debug, Clone, Default)]
pub struct SubagentPanelState {
    pub visible: bool,
    pub selected_index: usize,
    pub inspected_id: Option<String>,
    pub inspector_scroll: usize,
}

impl SubagentPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn toggle(&mut self) {
        self.visible = !self.visible;
    }

    pub fn select_next(&mut self, len: usize) {
        if len == 0 {
            return;
        }
        self.selected_index = (self.selected_index + 1) % len;
    }

    pub fn select_prev(&mut self, len: usize) {
        if len == 0 {
            return;
        }
        if self.selected_index == 0 {
            self.selected_index = len - 1;
        } else {
            self.selected_index -= 1;
        }
    }

    pub fn open_selected(&mut self, entries: &[SubagentEntry]) {
        if entries.is_empty() {
            return;
        }
        let idx = self.selected_index.min(entries.len() - 1);
        self.inspected_id = Some(entries[idx].id.clone());
        self.inspector_scroll = 0;
    }

    pub fn close_inspector(&mut self) {
        self.inspected_id = None;
        self.inspector_scroll = 0;
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.inspector_scroll = self.inspector_scroll.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.inspector_scroll += lines;
    }
}

fn status_badge(status: &SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Running => "● running",
        SubagentStatus::Completed {
            is_error: false, ..
        } => "✓ done",
        SubagentStatus::Completed { is_error: true, .. } => "✗ error",
        SubagentStatus::Cancelled => "⊘ cancelled",
    }
}

fn elapsed_text(entry: &SubagentEntry) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let end = entry.completed_at_ms.unwrap_or(now);
    let elapsed_ms = end - entry.started_at_ms;
    let elapsed_s = elapsed_ms / 1000;
    if elapsed_s < 60 {
        format!("{}s", elapsed_s)
    } else if elapsed_s < 3600 {
        format!("{}m {}s", elapsed_s / 60, elapsed_s % 60)
    } else {
        format!("{}h {}m", elapsed_s / 3600, (elapsed_s % 3600) / 60)
    }
}

fn tool_summary(entry: &SubagentEntry) -> String {
    match &entry.current_tool {
        Some(tool) => format!("→ {}", tool),
        None => String::new(),
    }
}

/// Render the subagent sidebar list.
pub fn render_subagent_sidebar_lines(
    entries: &[SubagentEntry],
    selected: usize,
    _width: usize,
) -> Vec<String> {
    if entries.is_empty() {
        return vec!["  (no subagents)".to_string()];
    }

    let mut lines = Vec::new();
    let selected = selected.min(entries.len() - 1);

    for (i, entry) in entries.iter().enumerate() {
        let is_selected = i == selected;
        let badge = status_badge(&entry.status);
        let elapsed = elapsed_text(entry);
        let tool = tool_summary(entry);

        let mut line = String::new();
        if is_selected {
            line.push_str("▸ ");
        } else {
            line.push_str("  ");
        }

        let role = truncate_to_width(&entry.role, 20);
        line.push_str(&role);
        let role_pad = " ".repeat(20 - str_display_width(&role));
        line.push_str(&role_pad);

        line.push(' ');
        line.push_str(badge);
        line.push(' ');
        line.push_str(&elapsed);

        if !tool.is_empty() {
            line.push(' ');
            line.push_str(&tool);
        }

        lines.push(line);
    }

    lines.push(format!(
        "  Ctrl+B hide · ↑↓ select · Enter inspect · {} subagents",
        entries.len()
    ));

    lines
}

fn transcript_item_lines(item: &SubagentTranscriptItem, width: usize) -> Vec<String> {
    match item {
        SubagentTranscriptItem::Prompt { text } => {
            let mut lines = vec![format!(
                "  [prompt] {}",
                truncate_to_width(text, width - 10)
            )];
            if str_display_width(text) > width - 10 {
                for line in text.lines().skip(1) {
                    lines.push(format!(
                        "            {}",
                        truncate_to_width(line, width - 12)
                    ));
                }
            }
            lines
        }
        SubagentTranscriptItem::AssistantText { text } => {
            let mut lines = Vec::new();
            for line in text.lines() {
                lines.push(format!(
                    "  [assistant] {}",
                    truncate_to_width(line, width - 12)
                ));
            }
            if lines.is_empty() {
                lines.push("  [assistant] ".to_string());
            }
            lines
        }
        SubagentTranscriptItem::ToolCall {
            name,
            target,
            output,
            is_error,
            done,
            ..
        } => {
            let status = if *done {
                if *is_error {
                    "✗"
                } else {
                    "✓"
                }
            } else {
                "…"
            };
            let target_trunc = truncate_to_width(target, width - 30);
            let mut lines = vec![format!(
                "  [tool] {} {} {} {}",
                status,
                name,
                target_trunc,
                if *is_error { "(error)" } else { "" }
            )];
            if let Some(out) = output {
                let out_trunc = truncate_to_width(out, width - 14);
                lines.push(format!("    output: {}", out_trunc));
            }
            lines
        }
        SubagentTranscriptItem::Error { message } => {
            vec![format!(
                "  [error] {}",
                truncate_to_width(message, width - 10)
            )]
        }
    }
}

/// Render the drill-in inspector for a single subagent.
pub fn render_subagent_inspector_lines(entry: &SubagentEntry, width: usize) -> Vec<String> {
    let mut lines = Vec::new();

    // Header
    lines.push(format!("═══ Subagent Inspector: {} ═══", entry.role));
    lines.push(format!("  id: {}", entry.id));
    lines.push(format!("  profile: {:?}", entry.profile));
    lines.push(format!("  model: {}", entry.model));
    lines.push(format!("  isolation: {}", entry.isolation));
    lines.push(format!("  status: {}", status_badge(&entry.status)));
    lines.push(format!("  elapsed: {}", elapsed_text(entry)));
    lines.push("─".repeat(width));

    // Transcript
    for item in &entry.transcript {
        let item_lines = transcript_item_lines(item, width);
        lines.extend(item_lines);
    }

    if entry.transcript.is_empty() {
        lines.push("  (no transcript yet)".to_string());
    }

    // Footer
    lines.push("─".repeat(width));
    lines.push("  Esc back · ↑↓ scroll".to_string());

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::subagent::SubagentProfile;

    fn make_entry(id: &str, role: &str, status: SubagentStatus) -> SubagentEntry {
        SubagentEntry {
            id: id.to_string(),
            role: role.to_string(),
            profile: SubagentProfile::Explore,
            model: "test-model".to_string(),
            isolation: "inherit".to_string(),
            status,
            current_tool: None,
            started_at_ms: 1000,
            completed_at_ms: None,
            transcript: Vec::new(),
        }
    }

    #[test]
    fn test_panel_toggle() {
        let mut panel = SubagentPanelState::new();
        assert!(!panel.visible);
        panel.toggle();
        assert!(panel.visible);
        panel.toggle();
        assert!(!panel.visible);
    }

    #[test]
    fn test_selection_bounds() {
        let mut panel = SubagentPanelState::new();
        panel.select_next(3);
        assert_eq!(panel.selected_index, 1);
        panel.select_next(3);
        assert_eq!(panel.selected_index, 2);
        panel.select_next(3);
        assert_eq!(panel.selected_index, 0);
        panel.select_prev(3);
        assert_eq!(panel.selected_index, 2);
        panel.select_prev(3);
        assert_eq!(panel.selected_index, 1);
    }

    #[test]
    fn test_drill_in_open_close() {
        let mut panel = SubagentPanelState::new();
        let entries = vec![
            make_entry("a", "Alpha", SubagentStatus::Running),
            make_entry("b", "Beta", SubagentStatus::Running),
        ];
        panel.selected_index = 1;
        panel.open_selected(&entries);
        assert_eq!(panel.inspected_id, Some("b".to_string()));
        panel.close_inspector();
        assert_eq!(panel.inspected_id, None);
    }

    #[test]
    fn test_sidebar_rendering() {
        let entries = vec![
            make_entry("a", "Alpha", SubagentStatus::Running),
            make_entry(
                "b",
                "Beta",
                SubagentStatus::Completed {
                    steps: 5,
                    is_error: false,
                },
            ),
        ];
        let lines = render_subagent_sidebar_lines(&entries, 0, 80);
        assert!(lines[0].contains("Alpha"));
        assert!(lines[0].contains("● running"));
        assert!(lines[1].contains("Beta"));
        assert!(lines[1].contains("✓ done"));
        assert!(lines.last().unwrap().contains("Ctrl+B hide"));
    }

    #[test]
    fn test_inspector_rendering() {
        let mut entry = make_entry("test", "Tester", SubagentStatus::Running);
        entry.transcript.push(SubagentTranscriptItem::Prompt {
            text: "Do something".to_string(),
        });
        entry
            .transcript
            .push(SubagentTranscriptItem::AssistantText {
                text: "Working on it".to_string(),
            });
        let lines = render_subagent_inspector_lines(&entry, 80);
        assert!(lines[0].contains("Subagent Inspector"));
        assert!(lines.iter().any(|l| l.contains("[prompt]")));
        assert!(lines.iter().any(|l| l.contains("[assistant]")));
        assert!(lines.last().unwrap().contains("Esc back"));
    }
}
