//! Readline-style line editor for the CLI REPL.
//!
//! Provides a `LineEditor` that manages an editable text buffer with cursor
//! positioning, word navigation, history, and key event handling.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Actions the editor can produce in response to a key event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorAction {
    /// No state change; caller should continue waiting for input.
    Continue,
    /// Buffer changed; caller should redraw the prompt line.
    Redraw,
    /// User submitted the current line (Enter).
    Submit(String),
    /// EOF received (Ctrl+D on empty line).
    Eof,
    /// User cycled the agent mode (Build → Plan → Chat → Build).
    CycleMode,
    /// User steered the in-flight turn with the current draft (Ctrl+Enter /
    /// Ctrl+J). Produced by the viewport, not the line editor itself.
    Steer(String),
    /// User answered a pending interactive approval (`true` = approve).
    ApprovalAnswer(bool),
    /// User cancelled the in-flight turn (Ctrl-C while busy / approval).
    CancelTurn,
    /// User asked to shut down while busy (Ctrl-D on an empty draft).
    Shutdown,
    /// User pressed a steer key with an empty draft while busy with queued prompts.
    PromoteQueuedSteer,
}

/// Readline-style line editor with cursor, history, and key handling.
#[derive(Debug, Clone, Default)]
pub struct LineEditor {
    buffer: String,
    cursor: usize,
    history: Vec<String>,
    history_index: Option<usize>,
    draft: Option<String>,
}

impl LineEditor {
    /// Create a new empty line editor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return a reference to the current buffer.
    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    /// Return the cursor position in character units.
    pub fn cursor_chars(&self) -> usize {
        self.cursor
    }

    /// Return a reference to the history entries.
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Set the buffer contents and place the cursor at the end.
    pub fn set_buffer(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.buffer = text;
        self.cursor = self.buffer.chars().count();
        self.history_index = None;
        self.draft = None;
    }

    /// Set the cursor position (clamped to valid range).
    pub fn set_cursor_chars(&mut self, pos: usize) {
        let max = self.buffer.chars().count();
        self.cursor = pos.min(max);
    }

    /// Add an entry to history if it is non-empty and not a duplicate of the last entry.
    pub fn push_history(&mut self, entry: impl Into<String>) {
        let entry = entry.into();
        let trimmed = entry.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if let Some(last) = self.history.last() {
            if *last == trimmed {
                return;
            }
        }
        self.history.push(trimmed);
    }

    /// Move cursor left by one character.
    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    /// Move cursor right by one character.
    pub fn move_right(&mut self) {
        let max = self.buffer.chars().count();
        if self.cursor < max {
            self.cursor += 1;
        }
    }

    /// Move cursor to the start of the current word.
    pub fn move_word_left(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let mut pos = self.cursor;
        while pos > 0 && chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        while pos > 0 && !chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        self.cursor = pos;
    }

    /// Move cursor to the end of the current word.
    pub fn move_word_right(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let max = chars.len();
        let mut pos = self.cursor;
        while pos < max {
            let ch = chars[pos];
            if ch.is_whitespace() {
                pos += 1;
                continue;
            }
            pos += 1;
            if pos >= max || chars[pos].is_whitespace() {
                break;
            }
        }
        self.cursor = pos;
    }

    /// Move cursor to the start of the line.
    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    /// Move cursor to the end of the line.
    pub fn move_end(&mut self) {
        self.cursor = self.buffer.chars().count();
    }

    /// Insert a character at the cursor position.
    pub fn insert_char(&mut self, c: char) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let mut chars = chars;
        chars.insert(self.cursor, c);
        self.buffer = chars.into_iter().collect();
        self.cursor += 1;
        self.history_index = None;
        self.draft = None;
    }

    /// Insert a multi-character string at the cursor position.
    pub fn insert_str(&mut self, text: &str) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let mut chars = chars;
        let insert_chars: Vec<char> = text.chars().collect();
        for (i, ch) in insert_chars.into_iter().enumerate() {
            chars.insert(self.cursor + i, ch);
        }
        self.buffer = chars.into_iter().collect();
        self.cursor += text.chars().count();
        self.history_index = None;
        self.draft = None;
    }

    /// Delete the character before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            let chars: Vec<char> = self.buffer.chars().collect();
            let mut chars = chars;
            chars.remove(self.cursor - 1);
            self.buffer = chars.into_iter().collect();
            self.cursor -= 1;
        }
        self.history_index = None;
        self.draft = None;
    }

    /// Delete the character at the cursor position.
    pub fn delete_char(&mut self) {
        let max = self.buffer.chars().count();
        if self.cursor < max {
            let chars: Vec<char> = self.buffer.chars().collect();
            let mut chars = chars;
            chars.remove(self.cursor);
            self.buffer = chars.into_iter().collect();
        }
        self.history_index = None;
        self.draft = None;
    }

    /// Delete from cursor back to the start of the current word (Ctrl+W).
    pub fn delete_word_backward(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let mut pos = self.cursor;
        while pos > 0 && chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        while pos > 0 && !chars[pos - 1].is_whitespace() {
            pos -= 1;
        }
        let mut chars = chars;
        chars.drain(pos..self.cursor);
        self.buffer = chars.into_iter().collect();
        self.cursor = pos;
        self.history_index = None;
        self.draft = None;
    }

    /// Delete from cursor to the start of the line (Ctrl+U).
    pub fn delete_to_start(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let mut chars = chars;
        chars.drain(0..self.cursor);
        self.buffer = chars.into_iter().collect();
        self.cursor = 0;
        self.history_index = None;
        self.draft = None;
    }

    /// Delete from cursor to the end of the line (Ctrl+K).
    pub fn delete_to_end(&mut self) {
        let chars: Vec<char> = self.buffer.chars().collect();
        let mut chars = chars;
        chars.drain(self.cursor..);
        self.buffer = chars.into_iter().collect();
        self.history_index = None;
        self.draft = None;
    }

    /// Clear the buffer (Ctrl+C).
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft = None;
    }

    /// Submit the current line, returning its contents.
    pub fn submit(&mut self) -> String {
        let line = self.buffer.clone();
        self.push_history(&line);
        self.buffer.clear();
        self.cursor = 0;
        self.history_index = None;
        self.draft = None;
        line
    }

    /// Navigate to the previous history entry.
    pub fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        if self.history_index.is_none() {
            self.draft = Some(self.buffer.clone());
            self.history_index = Some(self.history.len() - 1);
        } else if let Some(idx) = self.history_index {
            if idx > 0 {
                self.history_index = Some(idx - 1);
            }
        }
        if let Some(idx) = self.history_index {
            self.buffer = self.history[idx].clone();
            self.cursor = self.buffer.chars().count();
        }
    }

    /// Navigate to the next history entry.
    pub fn history_down(&mut self) {
        if let Some(idx) = self.history_index {
            if idx + 1 < self.history.len() {
                self.history_index = Some(idx + 1);
                self.buffer = self.history[idx + 1].clone();
                self.cursor = self.buffer.chars().count();
            } else {
                self.history_index = None;
                if let Some(draft) = self.draft.take() {
                    self.buffer = draft;
                    self.cursor = self.buffer.chars().count();
                }
            }
        }
    }

    /// Handle a key event and return the resulting action.
    pub fn handle_key(&mut self, key: KeyEvent) -> EditorAction {
        if key.kind == KeyEventKind::Release {
            return EditorAction::Continue;
        }

        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.insert_char('\n');
                EditorAction::Redraw
            }
            KeyCode::Enter => {
                let line = self.submit();
                EditorAction::Submit(line)
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.clear();
                EditorAction::Redraw
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if self.buffer.is_empty() {
                    EditorAction::Eof
                } else {
                    self.delete_char();
                    EditorAction::Redraw
                }
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_home();
                EditorAction::Redraw
            }
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_end();
                EditorAction::Redraw
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.delete_word_backward();
                EditorAction::Redraw
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.delete_to_start();
                EditorAction::Redraw
            }
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.delete_to_end();
                EditorAction::Redraw
            }
            KeyCode::Left if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_word_left();
                EditorAction::Redraw
            }
            KeyCode::Right if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_word_right();
                EditorAction::Redraw
            }
            KeyCode::Left => {
                self.move_left();
                EditorAction::Redraw
            }
            KeyCode::Right => {
                self.move_right();
                EditorAction::Redraw
            }
            KeyCode::Up => {
                self.history_up();
                EditorAction::Redraw
            }
            KeyCode::Down => {
                self.history_down();
                EditorAction::Redraw
            }
            KeyCode::Backspace => {
                self.backspace();
                EditorAction::Redraw
            }
            KeyCode::Delete => {
                self.delete_char();
                EditorAction::Redraw
            }
            KeyCode::Home => {
                self.move_home();
                EditorAction::Redraw
            }
            KeyCode::End => {
                self.move_end();
                EditorAction::Redraw
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.insert_char(c);
                EditorAction::Redraw
            }
            _ => EditorAction::Continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventState;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn ctrl(c: char) -> KeyEvent {
        key(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn test_cursor_movement_ascii() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello");
        assert_eq!(ed.cursor_chars(), 5);

        ed.move_left();
        assert_eq!(ed.cursor_chars(), 4);
        ed.move_left();
        assert_eq!(ed.cursor_chars(), 3);
        ed.move_right();
        assert_eq!(ed.cursor_chars(), 4);
        ed.move_right();
        ed.move_right();
        assert_eq!(ed.cursor_chars(), 5);

        ed.move_home();
        assert_eq!(ed.cursor_chars(), 0);
        ed.move_end();
        assert_eq!(ed.cursor_chars(), 5);
    }

    #[test]
    fn test_cursor_movement_utf8() {
        let mut ed = LineEditor::new();
        ed.set_buffer("héllo 🚀 世界");
        assert_eq!(ed.cursor_chars(), 10);

        ed.move_left();
        assert_eq!(ed.cursor_chars(), 9);
        ed.move_left();
        assert_eq!(ed.cursor_chars(), 8);
        ed.move_right();
        assert_eq!(ed.cursor_chars(), 9);
    }

    #[test]
    fn test_word_movement() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello world foo");
        ed.move_word_left();
        assert_eq!(ed.cursor_chars(), 12);
        ed.move_word_left();
        assert_eq!(ed.cursor_chars(), 6);
        ed.move_word_left();
        assert_eq!(ed.cursor_chars(), 0);

        ed.move_word_right();
        assert_eq!(ed.cursor_chars(), 5);
        ed.move_word_right();
        assert_eq!(ed.cursor_chars(), 11);
        ed.move_word_right();
        assert_eq!(ed.cursor_chars(), 15);
    }

    #[test]
    fn test_word_movement_multiple_spaces() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello   world");
        ed.move_word_left();
        assert_eq!(ed.cursor_chars(), 8);
        ed.move_word_left();
        assert_eq!(ed.cursor_chars(), 0);
    }

    #[test]
    fn test_insert_and_delete() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello");
        ed.set_cursor_chars(2);
        ed.insert_char('X');
        assert_eq!(ed.buffer(), "heXllo");
        assert_eq!(ed.cursor_chars(), 3);

        ed.backspace();
        assert_eq!(ed.buffer(), "hello");
        assert_eq!(ed.cursor_chars(), 2);

        ed.delete_char();
        assert_eq!(ed.buffer(), "helo");
        assert_eq!(ed.cursor_chars(), 2);
    }

    #[test]
    fn test_insert_utf8() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello");
        ed.set_cursor_chars(2);
        ed.insert_char('🚀');
        assert_eq!(ed.buffer(), "he🚀llo");
        assert_eq!(ed.cursor_chars(), 3);
    }

    #[test]
    fn test_ctrl_w_delete_word() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello world foo");
        ed.delete_word_backward();
        assert_eq!(ed.buffer(), "hello world ");
        ed.delete_word_backward();
        assert_eq!(ed.buffer(), "hello ");
    }

    #[test]
    fn test_ctrl_u_delete_to_start() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello world");
        ed.set_cursor_chars(6);
        ed.delete_to_start();
        assert_eq!(ed.buffer(), "world");
        assert_eq!(ed.cursor_chars(), 0);
    }

    #[test]
    fn test_ctrl_k_delete_to_end() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello world");
        ed.set_cursor_chars(6);
        ed.delete_to_end();
        assert_eq!(ed.buffer(), "hello ");
        assert_eq!(ed.cursor_chars(), 6);
    }

    #[test]
    fn test_ctrl_c_clear() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello");
        ed.clear();
        assert_eq!(ed.buffer(), "");
        assert_eq!(ed.cursor_chars(), 0);
    }

    #[test]
    fn test_ctrl_d_eof_and_delete() {
        let mut ed = LineEditor::new();
        let action = ed.handle_key(ctrl('d'));
        assert_eq!(action, EditorAction::Eof);

        ed.set_buffer("hello");
        ed.set_cursor_chars(2);
        let action = ed.handle_key(ctrl('d'));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.buffer(), "helo");
    }

    #[test]
    fn test_history_navigation() {
        let mut ed = LineEditor::new();
        ed.push_history("first");
        ed.push_history("second");
        ed.push_history("third");

        ed.set_buffer("draft");
        ed.history_up();
        assert_eq!(ed.buffer(), "third");
        ed.history_up();
        assert_eq!(ed.buffer(), "second");
        ed.history_up();
        assert_eq!(ed.buffer(), "first");
        ed.history_up();
        assert_eq!(ed.buffer(), "first");

        ed.history_down();
        assert_eq!(ed.buffer(), "second");
        ed.history_down();
        assert_eq!(ed.buffer(), "third");
        ed.history_down();
        assert_eq!(ed.buffer(), "draft");
    }

    #[test]
    fn test_history_duplicate_suppression() {
        let mut ed = LineEditor::new();
        ed.push_history("same");
        ed.push_history("same");
        ed.push_history("different");
        assert_eq!(ed.history().len(), 2);
        assert_eq!(ed.history()[0], "same");
        assert_eq!(ed.history()[1], "different");
    }

    #[test]
    fn test_history_edit_does_not_mutate() {
        let mut ed = LineEditor::new();
        ed.push_history("original");
        ed.history_up();
        assert_eq!(ed.buffer(), "original");
        ed.insert_char('X');
        assert_eq!(ed.buffer(), "originalX");
        assert_eq!(ed.history()[0], "original");
    }

    #[test]
    fn test_key_event_release_ignored() {
        let mut ed = LineEditor::new();
        let release = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: KeyEventState::NONE,
        };
        let action = ed.handle_key(release);
        assert_eq!(action, EditorAction::Continue);
        assert_eq!(ed.buffer(), "");
    }

    #[test]
    fn test_key_event_repeat_handled() {
        let mut ed = LineEditor::new();
        let repeat = KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Repeat,
            state: KeyEventState::NONE,
        };
        let action = ed.handle_key(repeat);
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.buffer(), "a");
    }

    #[test]
    fn test_handle_key_shortcuts() {
        let mut ed = LineEditor::new();
        ed.set_buffer("hello world");

        let action = ed.handle_key(ctrl('a'));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.cursor_chars(), 0);

        let action = ed.handle_key(ctrl('e'));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.cursor_chars(), 11);

        let action = ed.handle_key(key(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.cursor_chars(), 10);

        let action = ed.handle_key(key(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.cursor_chars(), 11);

        let action = ed.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.buffer(), "hello worl");

        let action = ed.handle_key(key(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.buffer(), "hello worl");
    }

    #[test]
    fn test_submit() {
        let mut ed = LineEditor::new();
        ed.set_buffer("my command");
        let line = ed.submit();
        assert_eq!(line, "my command");
        assert_eq!(ed.buffer(), "");
        assert_eq!(ed.cursor_chars(), 0);
        assert_eq!(ed.history(), &["my command"]);
    }

    #[test]
    fn test_shift_enter_inserts_newline() {
        let mut ed = LineEditor::new();
        ed.insert_char('h');
        ed.insert_char('e');
        ed.insert_char('l');
        ed.insert_char('l');
        ed.insert_char('o');
        let shift_enter = KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::SHIFT,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let action = ed.handle_key(shift_enter);
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(ed.buffer(), "hello\n");
        ed.insert_char('w');
        ed.insert_char('o');
        ed.insert_char('r');
        ed.insert_char('l');
        ed.insert_char('d');
        assert_eq!(ed.buffer(), "hello\nworld");
    }

    #[test]
    fn test_insert_str_multiline() {
        let mut ed = LineEditor::new();
        ed.insert_str("line1\nline2\nline3");
        assert_eq!(ed.buffer(), "line1\nline2\nline3");
        assert_eq!(ed.cursor_chars(), 17);
    }
}
