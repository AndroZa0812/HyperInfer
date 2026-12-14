//! Interactive session picker for `--resume` with no explicit target.
//!
//! Presents a compact framed list of recent sessions and lets the user
//! navigate with arrow keys, select with Enter, or bail with Esc/q.

use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;

/// Action requested by the user after handling a key event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    /// No selection yet; keep waiting for input.
    Continue,
    /// User selected the row at the given index.
    Select(usize),
    /// User wants to start a fresh session (Esc or 'q').
    Fresh,
    /// User aborted the picker (Ctrl-C).
    Abort,
    /// Redraw the picker (after navigation).
    Redraw,
}

/// Interactive picker state.
pub struct SessionPicker {
    rows: Vec<String>,
    selected: usize,
    /// Number of rows visible in the current render (set by render()).
    /// When rows.len() > visible_rows, navigation wraps within the visible window.
    visible_rows: usize,
}

impl SessionPicker {
    /// Create a new picker with the given pre-rendered rows.
    /// The first row is selected by default.
    pub fn new(rows: Vec<String>) -> Self {
        let selected = 0;
        let visible_rows = rows.len();
        Self {
            rows,
            selected,
            visible_rows,
        }
    }

    /// Handle a key event and return the resulting action.
    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction {
        match key.code {
            KeyCode::Up => {
                if self.rows.is_empty() {
                    return PickerAction::Continue;
                }
                let limit = self.visible_rows;
                if self.selected == 0 {
                    self.selected = limit - 1;
                } else {
                    self.selected -= 1;
                }
                PickerAction::Redraw
            }
            KeyCode::Down => {
                if self.rows.is_empty() {
                    return PickerAction::Continue;
                }
                let limit = self.visible_rows;
                if self.selected == limit - 1 {
                    self.selected = 0;
                } else {
                    self.selected += 1;
                }
                PickerAction::Redraw
            }
            KeyCode::Enter => {
                if self.rows.is_empty() {
                    PickerAction::Continue
                } else {
                    PickerAction::Select(self.selected)
                }
            }
            KeyCode::Esc => PickerAction::Fresh,
            KeyCode::Char('q') => PickerAction::Fresh,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                PickerAction::Abort
            }
            _ => PickerAction::Continue,
        }
    }

    /// Render the picker as a compact framed list.
    ///
    /// Shows at most `max_rows` entries; if there are more, appends a
    /// "… and N more" line. The selected row is marked with `▸` in
    /// reverse video.
    pub fn render(&mut self, title: &str, max_rows: usize) -> String {
        // Update visible_rows so navigation wraps within the visible window
        self.visible_rows = self.rows.len().min(max_rows);
        let mut out = String::new();

        // Top border with title
        let title_padded = format!(" {} ", title);
        let border_len = title_padded.chars().count().max(40);
        out.push_str(&format!("┌{}┐\n", "─".repeat(border_len)));
        out.push_str(&format!(
            "│{}{:>width$}│\n",
            title_padded,
            "",
            width = border_len - title_padded.chars().count()
        ));

        // Rows
        let display_count = self.rows.len().min(max_rows);
        for (i, row) in self.rows.iter().enumerate().take(display_count) {
            if i == self.selected {
                out.push_str(&format!("│\x1b[7m ▸ {}\x1b[0m\n", row));
            } else {
                out.push_str(&format!("│   {}\n", row));
            }
        }

        // Overflow indicator
        if self.rows.len() > max_rows {
            let remaining = self.rows.len() - max_rows;
            out.push_str(&format!("│   … and {} more\n", remaining));
        }

        // Footer hint
        out.push_str(&format!("└{}┘\n", "─".repeat(border_len)));
        out.push_str("↑/↓ select · Enter resume · Esc new session\n");

        out
    }

    /// Return the index of the currently selected row.
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// Return the total number of rows.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventKind;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: crossterm::event::KeyEventState::NONE,
        }
    }

    #[test]
    fn test_selection_wrap_around() {
        let mut picker = SessionPicker::new(vec![
            "session 1".to_string(),
            "session 2".to_string(),
            "session 3".to_string(),
        ]);

        // Down wraps to 0
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(picker.selected_index(), 1);
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(picker.selected_index(), 2);
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(picker.selected_index(), 0);

        // Up wraps to last
        picker.handle_key(key(KeyCode::Up));
        assert_eq!(picker.selected_index(), 2);
    }

    #[test]
    fn test_enter_returns_selected_index() {
        let mut picker = SessionPicker::new(vec!["session 1".to_string(), "session 2".to_string()]);
        picker.handle_key(key(KeyCode::Down));
        let action = picker.handle_key(key(KeyCode::Enter));
        assert_eq!(action, PickerAction::Select(1));
    }

    #[test]
    fn test_esc_and_q_return_fresh() {
        let mut picker = SessionPicker::new(vec!["session 1".to_string()]);
        assert_eq!(picker.handle_key(key(KeyCode::Esc)), PickerAction::Fresh);
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('q'))),
            PickerAction::Fresh
        );
    }

    #[test]
    fn test_ctrl_c_returns_abort() {
        let mut picker = SessionPicker::new(vec!["session 1".to_string()]);
        let ctrl_c = KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: crossterm::event::KeyEventState::NONE,
        };
        assert_eq!(picker.handle_key(ctrl_c), PickerAction::Abort);
        // Plain 'c' should still be Continue
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('c'))),
            PickerAction::Continue
        );
    }

    #[test]
    fn test_enter_without_navigation_selects_first() {
        let mut picker = SessionPicker::new(vec!["session 1".to_string(), "session 2".to_string()]);
        let action = picker.handle_key(key(KeyCode::Enter));
        assert_eq!(action, PickerAction::Select(0));
    }

    #[test]
    fn test_enter_on_empty_rows_continues() {
        let mut picker = SessionPicker::new(vec![]);
        let action = picker.handle_key(key(KeyCode::Enter));
        assert_eq!(action, PickerAction::Continue);
    }

    #[test]
    fn test_other_keys_continue() {
        let mut picker = SessionPicker::new(vec!["session 1".to_string()]);
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('x'))),
            PickerAction::Continue
        );
    }

    #[test]
    fn test_render_contains_marker_and_footer() {
        let mut picker = SessionPicker::new(vec!["session 1".to_string(), "session 2".to_string()]);
        let rendered = picker.render("Resume session", 10);
        assert!(rendered.contains("▸"));
        assert!(rendered.contains("↑/↓ select · Enter resume · Esc new session"));
        assert!(rendered.contains("session 1"));
        assert!(rendered.contains("session 2"));
    }

    #[test]
    fn test_render_overflow_indicator() {
        let rows: Vec<String> = (1..=15).map(|i| format!("session {}", i)).collect();
        let mut picker = SessionPicker::new(rows);
        let rendered = picker.render("Resume session", 10);
        assert!(rendered.contains("… and 5 more"));
    }

    #[test]
    fn test_navigation_clamped_to_visible_window() {
        // 15 rows, render with max 10 visible
        let rows: Vec<String> = (1..=15).map(|i| format!("session {}", i)).collect();
        let mut picker = SessionPicker::new(rows);
        picker.render("Resume session", 10);

        // Navigate down past index 9 should wrap to 0
        for _ in 0..10 {
            picker.handle_key(key(KeyCode::Down));
        }
        assert_eq!(picker.selected_index(), 0);

        // Navigate up from 0 should wrap to 9 (not 14)
        picker.handle_key(key(KeyCode::Up));
        assert_eq!(picker.selected_index(), 9);
    }
}
