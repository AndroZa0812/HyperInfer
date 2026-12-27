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
        if !self.visible {
            self.close_inspector();
        }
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
        self.inspector_scroll = self.inspector_scroll.saturating_add(lines);
    }

    pub fn scroll_down_clamped(&mut self, lines: usize, max_scroll: usize) {
        self.inspector_scroll = self.inspector_scroll.saturating_add(lines).min(max_scroll);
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

/// Strip ANSI escape sequences and non-printable control characters so untrusted
/// transcript text or metadata cannot inject terminal commands.
fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip CSI (\x1b[...<final>) or OSC (\x1b]...BEL/ST) sequences.
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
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
                _ => {}
            }
            continue;
        }
        if c == '\t' {
            out.push_str("    ");
        } else if c == '\r' || c.is_control() {
            // Drop other C0/C1 control characters.
        } else {
            out.push(c);
        }
    }
    out
}

/// Split sanitized text by lines and wrap each line to `max_width` display columns.
fn wrap_sanitized_lines(text: &str, max_width: usize) -> Vec<String> {
    let max_width = max_width.max(1);
    let mut wrapped = Vec::new();
    for raw_line in text.lines() {
        let clean = sanitize_terminal_text(raw_line);
        if clean.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_w = 0usize;
        for ch in clean.chars() {
            let mut buf = [0u8; 4];
            let ch_w = str_display_width(ch.encode_utf8(&mut buf));
            if current_w + ch_w > max_width && !current.is_empty() {
                wrapped.push(std::mem::take(&mut current));
                current_w = 0;
            }
            current.push(ch);
            current_w += ch_w;
        }
        if !current.is_empty() {
            wrapped.push(current);
        }
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }
    wrapped
}

fn tool_summary(entry: &SubagentEntry) -> String {
    match &entry.current_tool {
        Some(tool) => format!("→ {}", sanitize_terminal_text(tool)),
        None => String::new(),
    }
}

/// Render the subagent sidebar list.
pub fn render_subagent_sidebar_lines(
    entries: &[SubagentEntry],
    selected: usize,
    width: usize,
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

        let clean_role = sanitize_terminal_text(&entry.role);
        let role = truncate_to_width(&clean_role, 20);
        line.push_str(&role);
        let role_pad = " ".repeat(20usize.saturating_sub(str_display_width(&role)));
        line.push_str(&role_pad);

        line.push(' ');
        line.push_str(badge);
        line.push(' ');
        line.push_str(&elapsed);

        if !tool.is_empty() {
            line.push(' ');
            line.push_str(&tool);
        }

        if width > 0 {
            lines.push(truncate_to_width(&line, width));
        } else {
            lines.push(line);
        }
    }

    let hint = format!(
        "  Ctrl+B hide · ↑↓ select · Enter inspect · {} subagents",
        entries.len()
    );
    lines.push(if width > 0 {
        truncate_to_width(&hint, width)
    } else {
        hint
    });

    lines
}

/// Render a height-limited sidebar window that keeps the selected entry in view
/// and pins the footer hint at the bottom.
pub fn render_subagent_sidebar_window(
    entries: &[SubagentEntry],
    selected: usize,
    width: usize,
    max_rows: usize,
) -> Vec<String> {
    let all = render_subagent_sidebar_lines(entries, selected, width);
    if entries.is_empty() || all.len() <= max_rows || max_rows < 2 {
        return all;
    }
    let footer = all.last().cloned().unwrap_or_default();
    let rows = &all[..all.len() - 1];
    let body_budget = max_rows.saturating_sub(1).max(1);
    let sel = selected.min(rows.len().saturating_sub(1));
    let start = if sel >= body_budget {
        (sel + 1)
            .saturating_sub(body_budget)
            .min(rows.len().saturating_sub(body_budget))
    } else {
        0
    };
    let end = (start + body_budget).min(rows.len());
    let mut out = Vec::with_capacity(body_budget + 1);
    out.extend_from_slice(&rows[start..end]);
    out.push(footer);
    out
}

fn transcript_item_lines(item: &SubagentTranscriptItem, width: usize) -> Vec<String> {
    match item {
        SubagentTranscriptItem::Prompt { text } => {
            let wrapped = wrap_sanitized_lines(text, width.saturating_sub(12).max(1));
            let mut lines = Vec::with_capacity(wrapped.len());
            for (i, line) in wrapped.into_iter().enumerate() {
                if i == 0 {
                    lines.push(format!("  [prompt] {}", line));
                } else {
                    lines.push(format!("           {}", line));
                }
            }
            lines
        }
        SubagentTranscriptItem::AssistantText { text } => {
            let wrapped = wrap_sanitized_lines(text, width.saturating_sub(14).max(1));
            let mut lines = Vec::with_capacity(wrapped.len());
            for (i, line) in wrapped.into_iter().enumerate() {
                if i == 0 {
                    lines.push(format!("  [assistant] {}", line));
                } else {
                    lines.push(format!("              {}", line));
                }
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
            let clean_name = sanitize_terminal_text(name);
            let clean_target = sanitize_terminal_text(target);
            let target_trunc = truncate_to_width(&clean_target, width.saturating_sub(30).max(1));
            let header = format!(
                "  [tool] {} {} {} {}",
                status,
                clean_name,
                target_trunc,
                if *is_error { "(error)" } else { "" }
            );
            let mut lines = vec![truncate_to_width(&header, width)];
            if let Some(out) = output {
                lines.push("    output:".to_string());
                let wrapped = wrap_sanitized_lines(out, width.saturating_sub(6).max(1));
                for line in wrapped {
                    lines.push(format!("      {}", line));
                }
            }
            lines
        }
        SubagentTranscriptItem::Error { message } => {
            let wrapped = wrap_sanitized_lines(message, width.saturating_sub(11).max(1));
            let mut lines = Vec::with_capacity(wrapped.len());
            for (i, line) in wrapped.into_iter().enumerate() {
                if i == 0 {
                    lines.push(format!("  [error] {}", line));
                } else {
                    lines.push(format!("          {}", line));
                }
            }
            lines
        }
    }
}

/// Render the drill-in inspector for a single subagent.
pub fn render_subagent_inspector_lines(entry: &SubagentEntry, width: usize) -> Vec<String> {
    if width < 30 {
        return vec![truncate_to_width("Widen terminal to inspect", width)];
    }

    let mut lines = Vec::new();
    let clean_role = sanitize_terminal_text(&entry.role);
    let clean_id = sanitize_terminal_text(&entry.id);
    let clean_model = sanitize_terminal_text(&entry.model);
    let clean_iso = sanitize_terminal_text(&entry.isolation);

    // Header
    lines.push(truncate_to_width(
        &format!("═══ Subagent Inspector: {} ═══", clean_role),
        width,
    ));
    lines.push(truncate_to_width(&format!("  id: {}", clean_id), width));
    lines.push(format!("  profile: {:?}", entry.profile));
    lines.push(truncate_to_width(
        &format!("  model: {}", clean_model),
        width,
    ));
    lines.push(truncate_to_width(
        &format!("  isolation: {}", clean_iso),
        width,
    ));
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

/// Split inspector lines into `(pinned_header_len, pinned_footer_len, body_budget)`
/// that always fits within `max_rows` (collapsing chrome on very short terminals).
fn inspector_chrome_layout(total: usize, max_rows: usize) -> (usize, usize, usize) {
    let full_header = 8.min(total);
    let full_footer = 2.min(total.saturating_sub(full_header));
    if max_rows > full_header + full_footer {
        let body_budget = max_rows - full_header - full_footer;
        return (full_header, full_footer, body_budget);
    }
    // Compact chrome for very short terminals: 1-line title + 1-line footer hint.
    let compact_header = usize::from(max_rows >= 2).min(total);
    let compact_footer = usize::from(max_rows >= 3).min(total.saturating_sub(compact_header));
    let body_budget = max_rows
        .saturating_sub(compact_header + compact_footer)
        .max(1);
    (compact_header, compact_footer, body_budget)
}

/// Compute the maximum valid `inspector_scroll` offset for the given entry and viewport size.
pub fn inspector_max_scroll(entry: &SubagentEntry, width: usize, max_rows: usize) -> usize {
    let all = render_subagent_inspector_lines(entry, width);
    if all.len() <= max_rows || max_rows == 0 {
        return 0;
    }
    let (header_len, footer_len, body_budget) = inspector_chrome_layout(all.len(), max_rows);
    let body_len = all.len().saturating_sub(header_len + footer_len);
    body_len.saturating_sub(body_budget)
}

/// Render a height-limited, scrolled window of the inspector view so Up/Down/PgUp/PgDn
/// navigate through long transcripts while never exceeding `max_rows`.
pub fn render_subagent_inspector_window(
    entry: &SubagentEntry,
    width: usize,
    max_rows: usize,
    scroll: usize,
) -> Vec<String> {
    let all = render_subagent_inspector_lines(entry, width);
    if max_rows == 0 {
        return Vec::new();
    }
    if all.len() <= max_rows {
        return all;
    }
    let (header_len, footer_len, body_budget) = inspector_chrome_layout(all.len(), max_rows);
    let body_start = if header_len == 8 { 8 } else { 8.min(all.len()) };
    let body_end = all.len().saturating_sub(2.min(all.len()));
    let body = if body_start < body_end {
        &all[body_start..body_end]
    } else {
        &[]
    };
    let max_scroll = body.len().saturating_sub(body_budget);
    let clamped_scroll = scroll.min(max_scroll);

    let mut out = Vec::with_capacity(max_rows);
    out.extend_from_slice(&all[..header_len]);
    let end = (clamped_scroll + body_budget).min(body.len());
    out.extend_from_slice(&body[clamped_scroll..end]);
    if footer_len > 0 {
        out.extend_from_slice(&all[all.len() - footer_len..]);
    }
    out.truncate(max_rows);
    out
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
