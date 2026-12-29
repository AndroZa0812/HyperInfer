//! Terminal UI utilities: responsive banner, text wrapping, viewport management,
//! and interactive line reading with resize detection.

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use crate::agent::{AgentEvent, AgentPhase, ApprovalMode};
use crate::line_editor::{EditorAction, LineEditor};
use crate::subagent_registry::SubagentRegistry;
use crate::tui_subagents::SubagentPanelState;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::sync::Arc;

use crate::commands::filter_commands;

pub use crate::tui_banner::{
    animation_enabled, banner_height, play_startup_animation, render_banner_for_size,
    render_banner_frame,
};
pub use crate::tui_markdown::{format_latex_for_terminal, render_markdown_for_terminal};

/// Terminal dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self { cols: 80, rows: 24 }
    }
}

/// Check whether stdin and stdout are both connected to a TTY.
pub fn is_interactive_tty() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Query the current terminal size, clamping to sensible minimums.
pub fn current_terminal_size() -> TerminalSize {
    crossterm::terminal::size()
        .map(|(cols, rows)| TerminalSize {
            cols: cols.max(20),
            rows: rows.max(6),
        })
        .unwrap_or_default()
}

/// RAII guard that enables bracketed paste on construction and disables it on drop.
pub struct BracketedPasteGuard {
    enabled: bool,
}

impl BracketedPasteGuard {
    pub fn enter() -> Self {
        let enabled =
            crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste).is_ok();
        Self { enabled }
    }
}

impl Drop for BracketedPasteGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::execute!(io::stdout(), crossterm::event::DisableBracketedPaste);
        }
    }
}

/// RAII guard that enables raw mode on construction and disables it on drop.
pub struct RawModeGuard;

impl RawModeGuard {
    pub fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// RAII guard for the kitty keyboard enhancement protocol: enabling
/// `DISAMBIGUATE_ESCAPE_CODES` makes terminals report Ctrl+Enter
/// unambiguously (Enter with CONTROL) instead of collapsing it to plain
/// Enter. Pushed only when the terminal reports support; popped on drop.
///
/// Unix-only in practice: on Windows `supports_keyboard_enhancement`
/// always returns `Ok(false)` and the push/pop commands are unsupported,
/// so this is a no-op stub there.
#[cfg(unix)]
pub struct KeyboardEnhancementGuard {
    /// Whether the enhancement flags were actually pushed (and must be popped).
    pushed: bool,
}

#[cfg(not(unix))]
pub struct KeyboardEnhancementGuard;

#[cfg(unix)]
impl KeyboardEnhancementGuard {
    /// Query terminal support and push `DISAMBIGUATE_ESCAPE_CODES` if supported.
    pub fn enter() -> Self {
        let pushed = matches!(
            crossterm::terminal::supports_keyboard_enhancement(),
            Ok(true)
        ) && crossterm::execute!(
            io::stdout(),
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        )
        .is_ok();
        Self { pushed }
    }
}

#[cfg(not(unix))]
impl KeyboardEnhancementGuard {
    /// No-op on non-unix platforms (see type docs).
    pub fn enter() -> Self {
        Self
    }
}

impl Drop for KeyboardEnhancementGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.pushed {
            let _ =
                crossterm::execute!(io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
        }
    }
}

impl KeyboardEnhancementGuard {
    /// Whether enhancement flags were actually pushed (terminal supports
    /// kitty keyboard). Drives which steer key the UI advertises:
    /// Ctrl+Enter when enhanced, Alt+Enter otherwise.
    pub fn is_pushed(&self) -> bool {
        #[cfg(unix)]
        {
            self.pushed
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

/// Enables mouse reporting (wheel scrolling) for the loop's lifetime.
/// Full-frame redraws leave terminal-native scrollback empty, so wheel
/// history scrolling must be handled by the app; popped on drop.
pub struct MouseCaptureGuard {
    enabled: bool,
}

impl MouseCaptureGuard {
    pub fn enter() -> Self {
        let enabled =
            mouse_capture_enabled_for(std::env::var("HYPERCODE_NO_MOUSE").ok().as_deref())
                && crossterm::execute!(io::stdout(), crossterm::event::EnableMouseCapture).is_ok();
        Self { enabled }
    }
}

/// Mouse capture trades plain click-drag text selection for wheel
/// scrolling; `HYPERCODE_NO_MOUSE=1` opts out (restoring native
/// selection behavior).
fn mouse_capture_enabled_for(opt_out: Option<&str>) -> bool {
    !matches!(
        opt_out.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes")
    )
}

impl Drop for MouseCaptureGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::execute!(io::stdout(), crossterm::event::DisableMouseCapture);
        }
    }
}

/// Render a responsive Unicode box banner sized to the terminal width.
///
/// Delegates to the animated banner module's final frame for consistent
/// sizing and theming.
pub fn render_banner(title: &str, width: u16) -> String {
    render_banner_for_size(
        title,
        TerminalSize {
            cols: width,
            rows: 24,
        },
    )
}

/// Wrap text to a given width, splitting on whitespace when possible.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();

    for line in text.split('\n') {
        if line.is_empty() {
            lines.push(String::new());
            continue;
        }

        let mut current = String::new();
        for word in line.split(' ') {
            if word.is_empty() {
                continue;
            }

            if current.is_empty() {
                if word.chars().count() <= width {
                    current = word.to_string();
                } else {
                    let mut chars = word.chars().peekable();
                    while chars.peek().is_some() {
                        let chunk: String = chars.by_ref().take(width).collect();
                        lines.push(chunk);
                    }
                }
            } else if current.chars().count() + 1 + word.chars().count() <= width {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(current);
                current = String::new();
                if word.chars().count() <= width {
                    current = word.to_string();
                } else {
                    let mut chars = word.chars().peekable();
                    while chars.peek().is_some() {
                        let chunk: String = chars.by_ref().take(width).collect();
                        lines.push(chunk);
                    }
                }
            }
        }

        if !current.is_empty() {
            lines.push(current);
        }
    }

    lines
}

/// Estimate the terminal display width of a single character.
/// Delegates to unicode-width (wcwidth tables): wide CJK/emoji take 2
/// columns, combining marks and control chars take 0.
pub fn char_display_width(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Wrap text strictly by display width (no whitespace dropping).
fn wrap_chars(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut col_width = 0usize;
    for ch in text.chars() {
        let ch_w = char_display_width(ch);
        if col_width > 0 && col_width + ch_w > width {
            lines.push(current);
            current = String::new();
            col_width = 0;
        }
        current.push(ch);
        col_width += ch_w;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Total terminal display width of a string.
pub fn str_display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

/// Truncate a string so its display width fits within `width`,
/// appending `…` when characters were cut.
pub fn truncate_to_width(s: &str, width: usize) -> String {
    if str_display_width(s) <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let ch_w = char_display_width(ch);
        if used + ch_w > width.saturating_sub(1) {
            break;
        }
        out.push(ch);
        used += ch_w;
    }
    if width >= 1 {
        out.push('…');
    }
    out
}

/// Full-width dim horizontal rule separating frame zones (history /
/// command input / status strip).
fn separator_line(cols: usize) -> String {
    format!("\x1b[90m{}\x1b[0m", "─".repeat(cols.max(1)))
}

/// One selectable row in a TUI selection panel.
struct PickerRow {
    label: String,
    description: String,
}

/// Maximum number of rows visible at once inside a selection panel.
const PICKER_MAX_VISIBLE: usize = 8;

/// Scroll window over `total` rows that keeps `selected` visible with at
/// most `max_visible` rows. Returns `(start, count)`.
fn visible_window(selected: usize, total: usize, max_visible: usize) -> (usize, usize) {
    if total == 0 || max_visible == 0 {
        return (0, 0);
    }
    let count = total.min(max_visible);
    let start = selected
        .min(total - 1)
        .saturating_sub(count - 1)
        .min(total - count);
    (start, count)
}

const PICKER_FOOTER_HINT: &str = "↑↓ navigate · Tab/Enter accept · Esc close";

/// Render a bordered selection panel ("agy-style"): rounded border with a
/// dimmed title and an `n/total` scroll counter, `▸`-highlighted active
/// row, aligned label + dimmed description columns, and a footer hint line.
/// All lines fit within `cols` display columns.
fn render_selection_panel(
    title: &str,
    rows: &[PickerRow],
    selected: usize,
    cols: usize,
) -> Vec<String> {
    if rows.is_empty() {
        return Vec::new();
    }
    let inner = cols.saturating_sub(2);
    let selected = selected.min(rows.len() - 1);
    let counter = format!("{}/{}", selected + 1, rows.len());

    // Top border: `╭─ title ─…─ counter ─╮`, degrading gracefully when narrow.
    let top = {
        let left_w = str_display_width(title) + 3;
        let right_w = str_display_width(&counter) + 3;
        if inner.saturating_sub(left_w + right_w) >= 1 {
            format!(
                "╭─ \x1b[90m{}\x1b[0m {} \x1b[90m{}\x1b[0m ─╮",
                title,
                "─".repeat(inner - left_w - right_w),
                counter
            )
        } else if inner.saturating_sub(right_w + 1) >= 1 {
            format!(
                "╭{} \x1b[90m{}\x1b[0m ─╮",
                "─".repeat(inner - right_w),
                counter
            )
        } else {
            format!("╭{}╮", "─".repeat(inner))
        }
    };

    // Visible window and column layout. `row_space` is the content width
    // between the `│ ` prefix and the ` │` suffix.
    let (start, count) = visible_window(selected, rows.len(), PICKER_MAX_VISIBLE);
    let visible = &rows[start..start + count];
    let row_space = inner.saturating_sub(2);
    let any_desc = visible.iter().any(|r| !r.description.is_empty());
    let widest_label = visible
        .iter()
        .map(|r| str_display_width(&r.label))
        .max()
        .unwrap_or(0);
    let label_cap = if any_desc {
        row_space / 2
    } else {
        row_space.saturating_sub(2)
    };
    let label_field = widest_label
        .min(label_cap)
        .max(3)
        .min(row_space.saturating_sub(2));
    let desc_space = if any_desc {
        row_space.saturating_sub(label_field + 4)
    } else {
        0
    };

    let mut lines = vec![top];
    for (i, row) in visible.iter().enumerate() {
        let gi = start + i;
        let is_active = gi == selected;
        let label = truncate_to_width(&row.label, label_field);
        let pad = " ".repeat(label_field - str_display_width(&label));
        let mut line = String::from("│ ");
        if is_active {
            line.push_str(&format!("\x1b[7m▸ {}\x1b[0m{}", label, pad));
        } else {
            line.push_str(&format!("  {}{}", label, pad));
        }
        if any_desc && desc_space > 0 {
            line.push_str("  ");
            let desc = truncate_to_width(&row.description, desc_space);
            let pad = " ".repeat(desc_space - str_display_width(&desc));
            line.push_str(&format!("\x1b[90m{}{}\x1b[0m", desc, pad));
        }
        line.push_str(" │");
        lines.push(line);
    }

    // Bottom border + footer hint.
    lines.push(format!("╰{}╯", "─".repeat(inner)));
    lines.push(format!(
        "\x1b[90m{}\x1b[0m",
        truncate_to_width(&format!("  {}", PICKER_FOOTER_HINT), cols)
    ));
    lines
}

/// Format a diff preview to fit within the given width.
pub fn format_diff_preview_for_width(diff: &str, width: u16) -> String {
    let width = width.max(20) as usize;
    let cont_width = width.saturating_sub(2).max(1);
    let mut result = String::new();

    for line in diff.lines() {
        if line.chars().count() <= width {
            result.push_str(line);
            result.push('\n');
            continue;
        }
        let wrapped = wrap_text(line, cont_width);
        for (i, wline) in wrapped.iter().enumerate() {
            if i > 0 {
                result.push_str("  ");
            }
            result.push_str(wline);
            result.push('\n');
        }
    }

    result
}

/// Role/kind of a structured transcript entry (spec §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptKind {
    User,
    Assistant,
    ToolCall,
    ToolResult,
    Step,
    System,
    Error,
    Steer,
}

/// One structured transcript entry. `source` is the raw text (for
/// assistant entries: the final markdown source, retained so entries can
/// be re-rendered at a new width). `rendered` is a cols-keyed cache of
/// fully rendered display lines; `Some` on an assistant entry marks it
/// finalized (markdown-rendered), `None` means still streaming raw.
#[derive(Debug, Clone)]
pub struct TranscriptEntry {
    pub kind: TranscriptKind,
    pub source: String,
    pub queued: bool,
    rendered: Option<(u16, Vec<String>)>,
}

impl TranscriptEntry {
    pub fn new(kind: TranscriptKind, source: impl Into<String>) -> Self {
        Self {
            kind,
            source: source.into(),
            queued: false,
            rendered: None,
        }
    }
}

/// Slice plain text by display columns `[from, to)` (chars straddling a
/// boundary are included when they overlap the range).
fn slice_display_cols(s: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    for c in s.chars() {
        let w = char_display_width(c);
        if col + w > from && col < to {
            out.push(c);
        }
        col += w;
        if col >= to {
            break;
        }
    }
    out
}

/// Wrap the display-column segment `[from, to)` of an ANSI line in reverse
/// video (selection highlight). Existing sequences pass through; the
/// segment is closed with a reset (any style active before the segment
/// is not reopened after it — acceptable for selection highlighting).
fn highlight_segment(line: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    let mut opened = false;
    let mut closed = false;
    for item in parse_ansi_items(line) {
        match item {
            AnsiItem::Ansi(seq) => out.push_str(&seq),
            AnsiItem::Ch(c) => {
                let w = char_display_width(c);
                if !opened && col + w > from && col < to {
                    out.push_str("\x1b[7m");
                    opened = true;
                }
                if opened && !closed && col >= to {
                    out.push_str("\x1b[0m");
                    closed = true;
                }
                out.push(c);
                col += w;
                if opened && !closed && col >= to {
                    out.push_str("\x1b[0m");
                    closed = true;
                }
            }
        }
    }
    if opened && !closed {
        out.push_str("\x1b[0m");
    }
    out
}

/// Strip ANSI escape sequences, returning the plain text.
fn strip_ansi_codes(s: &str) -> String {
    parse_ansi_items(s)
        .into_iter()
        .filter_map(|item| match item {
            AnsiItem::Ch(c) => Some(c),
            AnsiItem::Ansi(_) => None,
        })
        .collect()
}

#[derive(Debug, Clone)]
enum AnsiItem {
    Ansi(String),
    Ch(char),
}

fn parse_ansi_items(line: &str) -> Vec<AnsiItem> {
    let mut items = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            let mut seq = String::from(c);
            if chars.peek() == Some(&'[') {
                seq.push(chars.next().unwrap());
                while let Some(&next) = chars.peek() {
                    seq.push(next);
                    chars.next();
                    // ECMA-48 CSI final bytes are 0x40..=0x7E ('@'..='~'),
                    // not just alphabetic (e.g. ESC[200~ bracketed paste).
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            items.push(AnsiItem::Ansi(seq));
        } else {
            items.push(AnsiItem::Ch(c));
        }
    }
    items
}

fn ansi_items_width(items: &[AnsiItem]) -> usize {
    items
        .iter()
        .map(|item| match item {
            AnsiItem::Ansi(_) => 0,
            AnsiItem::Ch(c) => char_display_width(*c),
        })
        .sum()
}

fn ansi_items_to_string(items: &[AnsiItem]) -> String {
    let mut out = String::new();
    for item in items {
        match item {
            AnsiItem::Ansi(seq) => out.push_str(seq),
            AnsiItem::Ch(c) => out.push(*c),
        }
    }
    out
}

/// Clip a line to `width` display columns (ANSI-aware), appending `…`
/// and a reset when characters were cut.
pub fn clip_ansi_to_width(line: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let items = parse_ansi_items(line);
    if ansi_items_width(&items) <= width {
        return line.to_string();
    }
    let limit = width.saturating_sub(1);
    let mut kept: Vec<AnsiItem> = Vec::new();
    let mut used = 0usize;
    let mut has_ansi = false;
    for item in items {
        match item {
            AnsiItem::Ansi(seq) => {
                has_ansi = true;
                kept.push(AnsiItem::Ansi(seq));
            }
            AnsiItem::Ch(c) => {
                let w = char_display_width(c);
                if used + w > limit {
                    break;
                }
                used += w;
                kept.push(AnsiItem::Ch(c));
            }
        }
    }
    let mut out = ansi_items_to_string(&kept);
    out.push('…');
    if has_ansi {
        out.push_str("\x1b[0m");
    }
    out
}

/// Overlay an ANSI badge (e.g. a tooltip) onto a display-column range of a
/// line, replacing the characters in that range while preserving ANSI codes
/// outside the range.
fn overlay_ansi_badge(
    base_line: &str,
    badge_ansi: &str,
    start_col: usize,
    end_col: usize,
) -> String {
    let items = parse_ansi_items(base_line);
    let mut out = String::new();
    let mut col = 0usize;
    let mut in_range = false;
    let mut badge_emitted = false;

    for item in items {
        match item {
            AnsiItem::Ansi(seq) => {
                if !in_range {
                    out.push_str(&seq);
                }
            }
            AnsiItem::Ch(c) => {
                let w = char_display_width(c);
                if !in_range && col + w > start_col {
                    // Pad to start_col if needed
                    if col < start_col {
                        out.push_str(&" ".repeat(start_col - col));
                    }
                    out.push_str("\x1b[0m");
                    out.push_str(badge_ansi);
                    out.push_str("\x1b[0m");
                    in_range = true;
                    badge_emitted = true;
                    col = start_col;
                }
                if in_range && col < end_col {
                    // Skip characters within the badge range
                    col += w;
                    continue;
                }
                if in_range && col >= end_col {
                    in_range = false;
                }
                out.push(c);
                col += w;
            }
        }
    }

    if !badge_emitted {
        // Badge range is beyond the line content; pad and append
        if col < start_col {
            out.push_str(&" ".repeat(start_col - col));
        }
        out.push_str("\x1b[0m");
        out.push_str(badge_ansi);
        out.push_str("\x1b[0m");
    }

    out
}

/// Word-wrap a possibly ANSI-colored line to `width` display columns.
/// ANSI sequences are zero-width and never split; long words hard-break.
fn wrap_ansi_line(line: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let items = parse_ansi_items(line);

    // Preserve a pure leading-space indent (e.g. markdown list indentation).
    let mut leading = String::new();
    let mut leading_items = 0usize;
    for item in &items {
        if matches!(item, AnsiItem::Ch(' ')) {
            leading.push(' ');
            leading_items += 1;
        } else {
            break;
        }
    }
    let rest = &items[leading_items..];

    // Split into words on space characters (ANSI items ride along).
    let mut words: Vec<Vec<AnsiItem>> = Vec::new();
    let mut current_word: Vec<AnsiItem> = Vec::new();
    for item in rest {
        match item {
            AnsiItem::Ch(' ') => {
                if !current_word.is_empty() {
                    words.push(std::mem::take(&mut current_word));
                }
            }
            other => current_word.push(other.clone()),
        }
    }
    if !current_word.is_empty() {
        words.push(current_word);
    }
    if words.is_empty() {
        return vec![leading];
    }

    let effective = width.saturating_sub(leading.chars().count()).max(1);
    let hard_chunks = |word: &[AnsiItem]| -> Vec<Vec<AnsiItem>> {
        let mut chunks: Vec<Vec<AnsiItem>> = Vec::new();
        let mut chunk: Vec<AnsiItem> = Vec::new();
        let mut used = 0usize;
        for item in word {
            match item {
                AnsiItem::Ansi(seq) => chunk.push(AnsiItem::Ansi(seq.clone())),
                AnsiItem::Ch(c) => {
                    let w = char_display_width(*c);
                    if used > 0 && used + w > effective {
                        chunks.push(std::mem::take(&mut chunk));
                        used = 0;
                    }
                    chunk.push(AnsiItem::Ch(*c));
                    used += w;
                }
            }
        }
        if !chunk.is_empty() {
            chunks.push(chunk);
        }
        chunks
    };

    let mut lines: Vec<Vec<AnsiItem>> = Vec::new();
    let mut current: Vec<AnsiItem> = Vec::new();
    let mut current_width = 0usize;
    for word in words {
        let word_width = ansi_items_width(&word);
        if word_width > effective {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            let chunks = hard_chunks(&word);
            let last_idx = chunks.len().saturating_sub(1);
            for (ci, chunk) in chunks.into_iter().enumerate() {
                if ci == last_idx {
                    current_width = ansi_items_width(&chunk);
                    current = chunk;
                } else {
                    lines.push(chunk);
                }
            }
        } else if current.is_empty() {
            current_width = word_width;
            current = word;
        } else if current_width + 1 + word_width <= effective {
            current.push(AnsiItem::Ch(' '));
            current.extend(word);
            current_width += 1 + word_width;
        } else {
            lines.push(std::mem::take(&mut current));
            current_width = word_width;
            current = word;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }

    // Close/reopen active SGR sequences across wrapped lines so a style
    // neither leaks onto following chrome nor vanishes at slice boundaries.
    let mut active: Vec<String> = Vec::new();
    lines
        .into_iter()
        .enumerate()
        .map(|(i, items)| {
            let reopen = if i == 0 {
                String::new()
            } else {
                active.concat()
            };
            let body = ansi_items_to_string(&items);
            for item in &items {
                if let AnsiItem::Ansi(seq) = item {
                    if seq == "\x1b[0m" || seq == "\x1b[m" {
                        active.clear();
                    } else if seq.ends_with('m') {
                        active.push(seq.clone());
                    }
                }
            }
            let mut line = format!("{}{}{}", if i == 0 { &leading } else { "" }, reopen, body);
            if !active.is_empty() {
                line.push_str("\x1b[0m");
            }
            line
        })
        .collect()
}

fn entry_body_width(cols: u16) -> usize {
    (cols as usize).saturating_sub(2).max(1)
}

/// Prefix wrapped body lines with a first-line gutter and hanging indent,
/// optionally styling every body line.
fn prefix_lines(wrapped: Vec<String>, first: &str, rest: &str, style: Option<&str>) -> Vec<String> {
    wrapped
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let prefix = if i == 0 { first } else { rest };
            match style {
                Some(code) => format!("{}{}{}{}", prefix, code, line, "\x1b[0m"),
                None => format!("{}{}", prefix, line),
            }
        })
        .collect()
}

fn push_gutter_line(out: &mut Vec<String>, first: &mut bool, body: String) {
    let prefix = if *first { "\x1b[36m▎\x1b[0m " } else { "  " };
    *first = false;
    out.push(format!("{}{}", prefix, body));
}

/// Render a finalized assistant entry: markdown-rendered body, cyan `▎`
/// gutter on the first line, hanging indent after. Preformatted lines
/// (code/mermaid/table boxes, display math) are never rewrapped — only
/// clipped to the body width.
fn render_assistant_final_lines(source: &str, cols: u16) -> Vec<String> {
    let body_width = entry_body_width(cols);
    let rendered = render_markdown_for_terminal(source, body_width as u16);
    let mut out: Vec<String> = Vec::new();
    let mut first = true;
    for line in rendered.lines() {
        let stripped = strip_ansi_codes(line);
        let preformatted = stripped.starts_with(|c: char| {
            matches!(c, '┌' | '└' | '│' | '├' | '╭' | '╰' | '┐' | '┘' | '┤')
        }) || line.starts_with("\x1b[36m  ");
        if preformatted {
            push_gutter_line(&mut out, &mut first, clip_ansi_to_width(line, body_width));
        } else {
            for wrapped in wrap_ansi_line(line, body_width) {
                push_gutter_line(&mut out, &mut first, wrapped);
            }
        }
    }
    if out.is_empty() {
        out.push("\x1b[36m▎\x1b[0m ".to_string());
    }
    out
}

/// Render a still-streaming assistant entry: raw source, prose-wrapped
/// under the cyan gutter (finalization replaces this with markdown).
fn render_assistant_streaming_lines(source: &str, cols: u16) -> Vec<String> {
    let body_width = entry_body_width(cols);
    prefix_lines(
        wrap_text(source, body_width),
        "\x1b[36m▎\x1b[0m ",
        "  ",
        None,
    )
}

/// Render one entry to display lines at `cols` (gutter + wrapped/clipped
/// body). Uses the cols-keyed cache when present and current.
fn render_entry_lines_at(entry: &TranscriptEntry, cols: u16, idx: usize) -> Vec<String> {
    let mut lines = render_entry_lines(entry, cols);
    if matches!(entry.kind, TranscriptKind::User | TranscriptKind::Steer) && idx > 0 {
        lines.insert(0, separator_line(cols as usize));
    }
    lines
}

fn render_entry_lines(entry: &TranscriptEntry, cols: u16) -> Vec<String> {
    let body_width = entry_body_width(cols);
    match entry.kind {
        TranscriptKind::User => {
            let source = if entry.queued {
                format!("{} …queued", entry.source)
            } else {
                entry.source.clone()
            };
            let style = if entry.queued { Some("\x1b[90m") } else { None };
            prefix_lines(
                wrap_text(&source, body_width),
                "\x1b[1;33m❯\x1b[0m ",
                "  ",
                style,
            )
        }
        TranscriptKind::Assistant => match &entry.rendered {
            Some((cached_cols, lines)) if *cached_cols == cols => lines.clone(),
            // Stale cache (finalized, different cols): re-render from source.
            Some(_) => render_assistant_final_lines(&entry.source, cols),
            None => render_assistant_streaming_lines(&entry.source, cols),
        },
        TranscriptKind::ToolCall => {
            let flat = entry
                .source
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let line = truncate_to_width(&flat, body_width);
            vec![format!("\x1b[2;33m⚙\x1b[0m {}", line)]
        }
        TranscriptKind::ToolResult => {
            let trimmed = entry.source.trim_start();
            let (prefix, body) = match trimmed.strip_prefix('✗') {
                Some(rest) => ("\x1b[1;31m✗\x1b[0m ", rest.trim_start().to_string()),
                None => ("\x1b[32m✓\x1b[0m ", entry.source.clone()),
            };
            prefix_lines(wrap_text(&body, body_width), prefix, "  ", None)
        }
        TranscriptKind::Step | TranscriptKind::System => prefix_lines(
            wrap_text(&entry.source, body_width),
            "  ",
            "  ",
            Some("\x1b[90m"),
        ),
        TranscriptKind::Error => prefix_lines(
            wrap_text(&entry.source, body_width),
            "\x1b[1;31m✗\x1b[0m ",
            "  ",
            Some("\x1b[31m"),
        ),
        TranscriptKind::Steer => prefix_lines(
            wrap_text(&entry.source, body_width),
            "\x1b[90m↪\x1b[0m ",
            "  ",
            Some("\x1b[90m"),
        ),
    }
}

/// Mouse text selection over the transcript in content coordinates:
/// wrapped-line indices plus display columns within the body (gutter
/// excluded). `end` follows the drag; normalize before use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionRange {
    pub start_line: usize,
    pub start_col: u16,
    pub end_line: usize,
    pub end_col: u16,
}

impl SelectionRange {
    fn normalized(&self) -> (usize, u16, usize, u16) {
        if (self.start_line, self.start_col) <= (self.end_line, self.end_col) {
            (self.start_line, self.start_col, self.end_line, self.end_col)
        } else {
            (self.end_line, self.end_col, self.start_line, self.start_col)
        }
    }
}

/// OSC 52 clipboard sequence for `text` (terminal sets the clipboard).
pub fn osc52_sequence(text: &str) -> String {
    use base64::Engine;
    format!(
        "\x1b]52;c;{}\x07",
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    )
}

/// A pending interactive approval request shown by the viewport (spec §5):
/// the tool-call `preview` and the `reason` approval is required.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub preview: String,
    pub reason: String,
}

/// Commands from the UI loop to the agent task (unified loop, spec §1).
/// `Prompt` commands queue in the channel itself while a turn runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCmd {
    /// Submit a prompt (or slash command) for processing.
    Prompt(String),
    /// Steer the in-flight turn; the agent task pushes it onto the steer
    /// queue. While idle the loop converts this to `Prompt` (spec §7).
    Steer(String),
    /// Cancel the in-flight turn only (queued prompts are kept).
    CancelTurn,
    /// Apply a new approval mode (agent is the source of truth, spec §8).
    SetApprovalMode(ApprovalMode),
    /// Busy Ctrl-D / EOF: cancel the turn, discard the queue, exit.
    Shutdown,
    /// Promote the oldest queued prompt to a steer on the in-flight turn.
    PromoteQueuedToSteer,
}

/// What kind of yes/no question an `ApprovalRequest` asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalRequestKind {
    /// A tool-call approval (`ApprovalHandler::approve`).
    Approval,
    /// A free-form confirmation (`/update` proceed prompt).
    Confirm,
}

/// A yes/no request from the agent task to the UI loop; dropping the
/// responder (or the UI channel) resolves the ask as deny.
#[derive(Debug)]
pub struct ApprovalRequest {
    pub kind: ApprovalRequestKind,
    pub preview: String,
    pub reason: String,
    pub respond_to: tokio::sync::oneshot::Sender<bool>,
}

/// Updates from the agent task to the UI loop. `AgentEvent`s are forwarded
/// verbatim (`AgentEvent: Clone`, verified against `ToolCall`/`ToolOutput`/
/// `Usage`/`GateResult` derives) and mapped to transcript entries by the
/// UI loop; repl-command output rides the `System`/`Error` variants.
#[derive(Debug)]
pub enum UiUpdate {
    Agent(AgentEvent),
    System(String),
    Error(String),
    ClearTranscript,
    ApprovalModeChanged(ApprovalMode),
    ApprovalRequest(ApprovalRequest),
    /// A queued prompt has started processing (its user entry flips from
    /// queued to started).
    PromptStarted(String),
    /// Rebuild the visible transcript from persisted session history
    /// (resume): user/assistant/tool entries rendered as at exit.
    RebuildTranscript {
        messages: Vec<hyperinfer_core::ChatMessage>,
    },
    /// Processing of one prompt finished. `should_exit` is `/quit`.
    TurnFinished {
        should_exit: bool,
    },
    /// Discovered model ids for completion refresh.
    ModelsUpdated(Vec<String>),
    /// Active primary model changed (e.g. via `/model` or `/resume`).
    ModelChanged(String),
    /// One-line background update notice for the status strip.
    UpdateNotice(String),
}

/// Viewport state for the interactive TUI.
pub struct TuiViewport {
    pub size: TerminalSize,
    pub title: String,
    pub transcript: Vec<TranscriptEntry>,
    pub status_bar: String,
    pub prompt_label: String,
    pub input_buffer: String,
    pub cursor_chars: usize,
    pub popup_items: Vec<String>,
    pub editor: LineEditor,
    pub popup_selected: Option<usize>,
    pub scroll_offset: usize,
    /// Whether the viewport is currently in command palette mode.
    pub command_palette_mode: bool,
    /// Command palette prefix (what the user has typed after /).
    pub command_palette_prefix: String,
    /// Command palette selected index.
    pub command_palette_selected: usize,
    /// Command palette matches.
    pub command_palette_matches: Vec<&'static crate::commands::SlashCommandSpec>,
    /// Autocompletion context (workspace root, models, etc.)
    pub completion_context: crate::completions::CompletionContext,
    /// Current completion candidates
    pub completion_candidates: Vec<crate::completions::CompletionCandidate>,
    /// Index of selected completion candidate
    pub completion_selected: usize,
    /// Current agent approval mode for the mode badge.
    pub approval_mode: ApprovalMode,
    /// The approval mode to restore when cycling back to Build mode.
    pub build_approval_mode: ApprovalMode,
    /// One-line update notice (set once per session by the background
    /// update check), appended dimmed to the status line.
    pub update_notice: Option<String>,
    /// Busy spinner/phase/elapsed state while a turn runs; rendered in
    /// the status strip and advanced by `tick_activity`.
    pub busy_activity: Option<LiveActivityState>,
    /// Whether a turn is currently running (drives busy key semantics).
    pub busy: bool,
    /// Active mouse text selection over the transcript, in content
    /// coordinates (wrapped line index + display column within the body,
    /// i.e. excluding the 2-col gutter). Set by mouse drag; cleared by
    /// any keypress or a click outside the transcript.
    pub selection: Option<SelectionRange>,
    /// Text copied by the last completed mouse selection, awaiting OSC 52
    /// emission by the loop (copy-on-release, like modern TUIs).
    pub pending_copy: Option<String>,
    /// Prompts waiting behind the running turn (rendered as `queued: N`
    /// in the busy status segment). Mirrored from `UiLoopState`, which
    /// owns the queue transitions.
    pub queued_count: usize,
    /// Whether the scroll-to-bottom button is currently hovered.
    pub hover_scroll_bottom: bool,
    /// Screen rect of the scroll-to-bottom button: (row, col_start, col_end_exclusive).
    scroll_bottom_button_rect: std::cell::RefCell<Option<(u16, u16, u16)>>,
    /// Pending interactive approval request, if any; while set, approval
    /// keys take precedence over the draft editor (spec §5).
    pub pending_approval: Option<PendingApproval>,
    /// Whether the terminal accepted kitty keyboard enhancement (set from
    /// `KeyboardEnhancementGuard` at loop start). Selects the advertised
    /// steer key: Ctrl+Enter when enhanced, Alt+Enter otherwise.
    pub kitty_keyboard: bool,
    /// Bumped on every transcript mutation; keys the wrapped-lines cache.
    transcript_version: u64,
    /// Cached wrapped transcript keyed by (cols, transcript_version) so a
    /// frame doesn't re-wrap the whole history several times over.
    wrapped_cache: std::cell::RefCell<Option<(u16, u64, Vec<String>)>>,
    /// Current banner animation frame (0..=FINAL_BANNER_FRAME).
    pub banner_anim_frame: usize,
    /// Subagent panel state (sidebar + inspector).
    pub subagent_panel: SubagentPanelState,
    /// Shared subagent registry for live status updates.
    subagent_registry: Arc<std::sync::RwLock<SubagentRegistry>>,
    /// Active live execution plan rendered pinned above the input bar.
    pub plan_state: Option<crate::plan::PlanState>,
    /// Whether the pinned plan panel is visible (toggled by user).
    pub plan_visible: bool,
}

impl TuiViewport {
    pub fn new(title: impl Into<String>, size: TerminalSize) -> Self {
        Self {
            size,
            title: title.into(),
            transcript: Vec::new(),
            status_bar: String::new(),
            prompt_label: "> ".to_string(),
            input_buffer: String::new(),
            cursor_chars: 0,
            popup_items: Vec::new(),
            editor: LineEditor::new(),
            popup_selected: None,
            scroll_offset: 0,
            command_palette_mode: false,
            command_palette_prefix: String::new(),
            command_palette_selected: 0,
            command_palette_matches: Vec::new(),
            completion_context: crate::completions::CompletionContext {
                workspace_root: None,
                models: Vec::new(),
                mcp_servers: Vec::new(),
                skills: Vec::new(),
                max_results: 20,
            },
            completion_candidates: Vec::new(),
            completion_selected: 0,
            approval_mode: ApprovalMode::default(),
            build_approval_mode: ApprovalMode::default(),
            update_notice: None,
            busy_activity: None,
            busy: false,
            queued_count: 0,
            hover_scroll_bottom: false,
            scroll_bottom_button_rect: std::cell::RefCell::new(None),
            pending_approval: None,
            selection: None,
            pending_copy: None,
            kitty_keyboard: false,
            transcript_version: 0,
            wrapped_cache: std::cell::RefCell::new(None),
            banner_anim_frame: crate::tui_banner::FINAL_BANNER_FRAME,
            subagent_panel: SubagentPanelState::new(),
            subagent_registry: Arc::new(std::sync::RwLock::new(SubagentRegistry::new())),
            plan_state: None,
            plan_visible: true,
        }
    }

    /// Set the shared subagent registry for live status updates.
    pub fn with_subagent_registry(
        mut self,
        registry: Arc<std::sync::RwLock<SubagentRegistry>>,
    ) -> Self {
        self.subagent_registry = registry;
        self
    }

    /// Update or clear the active live execution plan.
    pub fn set_plan_state(&mut self, plan: Option<crate::plan::PlanState>) {
        self.plan_state = plan.filter(|p| !p.is_empty());
    }

    /// Toggle visibility of the pinned execution plan panel.
    pub fn toggle_plan_visible(&mut self) {
        self.plan_visible = !self.plan_visible;
    }

    /// Render the pinned live execution plan panel (empty when hidden, no steps,
    /// or terminal height is too small to preserve transcript rows).
    pub fn plan_lines(&self) -> Vec<String> {
        if !self.plan_visible {
            return Vec::new();
        }
        let Some(plan) = self.plan_state.as_ref().filter(|p| !p.is_empty()) else {
            return Vec::new();
        };
        // Reserve rows for separators (2), prompt, status bar, active picker
        // panel, and at least 2 transcript rows so the plan panel never
        // overflows short panes.
        const MIN_TRANSCRIPT_ROWS: usize = 2;
        let reserved = 2
            + self.prompt_lines().len()
            + self.status_lines().len()
            + self.panel_height()
            + MIN_TRANSCRIPT_ROWS;
        let max_plan_rows = (self.size.rows as usize).saturating_sub(reserved);
        if max_plan_rows == 0 {
            return Vec::new();
        }

        let cols = (self.size.cols as usize).max(1);
        let mut lines = Vec::new();
        let header_plain = format!("Plan ({}/{})", plan.completed_count(), plan.total_count());
        let header_fit = if str_display_width(&header_plain) > cols {
            truncate_to_width(&header_plain, cols)
        } else {
            header_plain
        };
        lines.push(format!("\x1b[1;36m{}\x1b[0m", header_fit));

        const MAX_VISIBLE_STEPS: usize = 6;
        let max_step_rows = max_plan_rows.saturating_sub(1).min(MAX_VISIBLE_STEPS);
        if max_step_rows == 0 {
            return lines;
        }
        let total = plan.steps.len();
        let show_count = if total > max_step_rows {
            max_step_rows.saturating_sub(1)
        } else {
            total
        };
        for step in plan.steps.iter().take(show_count) {
            let color = match step.status {
                crate::plan::PlanStepStatus::Completed => "\x1b[32m",
                crate::plan::PlanStepStatus::InProgress => "\x1b[33m",
                crate::plan::PlanStepStatus::Failed => "\x1b[31m",
                crate::plan::PlanStepStatus::Skipped => "\x1b[90m",
                crate::plan::PlanStepStatus::Pending => "\x1b[0m",
            };
            let safe_content = crate::plan::sanitize_terminal_text(&step.content);
            let plain = format!("  {} {}", step.status.icon(), safe_content);
            let fit = if str_display_width(&plain) > cols {
                truncate_to_width(&plain, cols)
            } else {
                plain
            };
            lines.push(format!("{}{}\x1b[0m", color, fit));
        }
        if total > max_step_rows {
            let more_plain = format!("  … (+{} more)", total - show_count);
            let fit = if str_display_width(&more_plain) > cols {
                truncate_to_width(&more_plain, cols)
            } else {
                more_plain
            };
            lines.push(format!("\x1b[90m{}\x1b[0m", fit));
        }
        lines
    }

    fn touch_transcript(&mut self) {
        self.transcript_version = self.transcript_version.wrapping_add(1);
    }

    /// Start the banner animation from frame 0.
    pub fn start_banner_animation(&mut self) {
        self.banner_anim_frame = 0;
    }

    /// Set whether a turn is currently running.
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
    }

    /// Set the running state, keeping `busy` and `busy_activity` in sync
    /// (the loop must never show one without the other): starting a turn
    /// seeds a waiting-for-model activity when none exists; stopping
    /// clears both.
    pub fn set_turn_running(&mut self, running: bool) {
        self.busy = running;
        if running {
            if self.busy_activity.is_none() {
                let mut activity = LiveActivityState::new();
                activity.set_phase(AgentPhase::WaitingForModel, None);
                self.busy_activity = Some(activity);
            }
        } else {
            self.busy_activity = None;
        }
    }

    /// Set or clear the pending interactive approval request.
    pub fn set_pending_approval(&mut self, pending: Option<PendingApproval>) {
        self.pending_approval = pending;
    }

    /// Set the approval mode and update the build mode if not in Plan/ChatOnly.
    pub fn set_approval_mode(&mut self, mode: ApprovalMode) {
        self.approval_mode = mode;
        if !matches!(mode, ApprovalMode::Plan | ApprovalMode::ChatOnly) {
            self.build_approval_mode = mode;
        }
    }

    fn sync_from_editor(&mut self) {
        self.input_buffer = self.editor.buffer().to_string();
        self.cursor_chars = self.editor.cursor_chars();
    }

    fn sync_to_editor(&mut self) {
        if self.input_buffer != self.editor.buffer() {
            self.editor.set_buffer(self.input_buffer.clone());
        }
        if self.cursor_chars != self.editor.cursor_chars() {
            self.editor.set_cursor_chars(self.cursor_chars);
        }
    }

    pub fn on_resize(&mut self, cols: u16, rows: u16) {
        self.size = TerminalSize {
            cols: cols.max(20),
            rows: rows.max(6),
        };
        // Re-render finalized (cached) entries from source at the new
        // width; other kinds simply rewrap at render time.
        let new_cols = self.size.cols;
        for entry in &mut self.transcript {
            if entry.rendered.is_some() {
                let lines = render_entry_lines(entry, new_cols);
                entry.rendered = Some((new_cols, lines));
            }
        }
        self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
    }

    /// Append an entry, preserving absolute scroll position when the
    /// user has scrolled up (spec §9). Returns the new entry's index.
    fn append_entry(&mut self, entry: TranscriptEntry) -> usize {
        let idx = self.transcript.len();
        let added = render_entry_lines_at(&entry, self.size.cols, idx).len() as i64;
        self.transcript.push(entry);
        self.touch_transcript();
        self.adjust_scroll_for_line_delta(added);
        idx
    }

    /// Grow/shrink `scroll_offset` by a line-count delta below the
    /// viewport so the visible window keeps its absolute position.
    /// No-op (stays pinned to the bottom) when not scrolled up.
    fn adjust_scroll_for_line_delta(&mut self, delta: i64) {
        if self.scroll_offset > 0 {
            let next = (self.scroll_offset as i64 + delta).max(0) as usize;
            self.scroll_offset = next.min(self.max_scroll_offset());
        }
    }

    /// Push a structured entry. Assistant entries are finalized
    /// (markdown-rendered) immediately. Returns the entry index.
    pub fn push_entry(&mut self, kind: TranscriptKind, source: impl Into<String>) -> usize {
        let mut entry = TranscriptEntry::new(kind, source);
        if matches!(kind, TranscriptKind::Assistant) {
            let lines = render_assistant_final_lines(&entry.source, self.size.cols);
            entry.rendered = Some((self.size.cols, lines));
        }
        self.append_entry(entry)
    }

    /// Push a user entry, marked queued (dimmed, `…queued`) until
    /// `mark_user_started` is called. Returns the entry index.
    pub fn push_user(&mut self, text: impl Into<String>) -> usize {
        let mut entry = TranscriptEntry::new(TranscriptKind::User, text);
        entry.queued = true;
        self.append_entry(entry)
    }

    /// Clear the queued flag on a user entry (its turn has started).
    pub fn mark_user_started(&mut self, idx: usize) {
        let Some(entry) = self.transcript.get(idx) else {
            return;
        };
        let before = render_entry_lines_at(entry, self.size.cols, idx).len() as i64;
        self.transcript[idx].queued = false;
        self.touch_transcript();
        let after = render_entry_lines_at(&self.transcript[idx], self.size.cols, idx).len() as i64;
        self.adjust_scroll_for_line_delta(after - before);
    }

    /// Promote the oldest queued user entry to a steer on the in-flight turn.
    /// Returns `true` if an entry was promoted, `false` if none were queued.
    pub fn promote_first_queued_to_steer(&mut self) -> bool {
        let idx = self
            .transcript
            .iter()
            .position(|e| matches!(e.kind, TranscriptKind::User) && e.queued);
        let Some(idx) = idx else {
            return false;
        };
        let before = render_entry_lines_at(&self.transcript[idx], self.size.cols, idx).len() as i64;
        self.transcript[idx].kind = TranscriptKind::Steer;
        self.transcript[idx].queued = false;
        self.transcript[idx].rendered = None;
        self.touch_transcript();
        let after = render_entry_lines_at(&self.transcript[idx], self.size.cols, idx).len() as i64;
        self.adjust_scroll_for_line_delta(after - before);
        true
    }

    /// Begin a streaming assistant entry (raw while deltas append).
    /// Returns the entry index.
    pub fn begin_assistant(&mut self) -> usize {
        self.append_entry(TranscriptEntry::new(
            TranscriptKind::Assistant,
            String::new(),
        ))
    }

    /// Append a streamed delta to an assistant entry.
    pub fn append_assistant_delta(&mut self, idx: usize, text: impl Into<String>) {
        let text = text.into();
        let Some(entry) = self.transcript.get(idx) else {
            return;
        };
        if !matches!(entry.kind, TranscriptKind::Assistant) {
            return;
        }
        let before = render_entry_lines(entry, self.size.cols).len() as i64;
        let entry = &mut self.transcript[idx];
        entry.source.push_str(&text);
        entry.rendered = None;
        self.touch_transcript();
        let after = render_entry_lines(&self.transcript[idx], self.size.cols).len() as i64;
        self.adjust_scroll_for_line_delta(after - before);
    }

    /// Finalize an assistant entry: render its markdown source now and
    /// cache the rendered lines at the current width.
    pub fn finalize_assistant(&mut self, idx: usize) {
        let Some(entry) = self.transcript.get(idx) else {
            return;
        };
        if !matches!(entry.kind, TranscriptKind::Assistant) {
            return;
        }
        let before = render_entry_lines(entry, self.size.cols).len() as i64;
        let lines = render_assistant_final_lines(&entry.source, self.size.cols);
        self.transcript[idx].rendered = Some((self.size.cols, lines));
        self.touch_transcript();
        let after = render_entry_lines(&self.transcript[idx], self.size.cols).len() as i64;
        self.adjust_scroll_for_line_delta(after - before);
    }

    /// Compat shim for existing callers: plain line as a `System` entry,
    /// following the same scroll-preservation policy as other appends.
    pub fn push_transcript(&mut self, line: impl Into<String>) {
        self.push_entry(TranscriptKind::System, line);
    }

    /// Set/replace the busy activity shown in the status strip.
    /// Passing `AgentPhase::Idle` clears it.
    pub fn set_busy_activity(&mut self, phase: AgentPhase, detail: Option<String>) {
        if matches!(phase, AgentPhase::Idle) {
            self.busy_activity = None;
            return;
        }
        match &mut self.busy_activity {
            Some(activity) => activity.set_phase(phase, detail),
            None => {
                let mut activity = LiveActivityState::new();
                activity.set_phase(phase, detail);
                self.busy_activity = Some(activity);
            }
        }
    }

    /// Clear the busy activity from the status strip.
    pub fn clear_busy_activity(&mut self) {
        self.busy_activity = None;
    }

    /// Advance the busy spinner one frame (called on poll ticks).
    pub fn tick_activity(&mut self) {
        if let Some(activity) = &mut self.busy_activity {
            activity.tick();
        }
    }

    pub fn clear_transcript(&mut self) {
        self.transcript.clear();
        self.plan_state = None;
        self.touch_transcript();
        self.scroll_offset = 0;
    }

    pub fn set_popup_items(&mut self, items: Vec<String>) {
        self.popup_items = items;
        self.popup_selected = if self.popup_items.is_empty() {
            None
        } else {
            Some(0)
        };
    }

    pub fn clear_popup(&mut self) {
        self.popup_items.clear();
        self.popup_selected = None;
    }

    pub fn status_lines(&self) -> Vec<String> {
        let mode_badge = match self.approval_mode {
            ApprovalMode::AutoApprove
            | ApprovalMode::SmartSandbox
            | ApprovalMode::ApproveMutations
            | ApprovalMode::ApproveAll => "\x1b[32m[BUILD]\x1b[0m",
            ApprovalMode::Plan => "\x1b[33m[PLAN]\x1b[0m",
            ApprovalMode::ChatOnly => "\x1b[34m[CHAT]\x1b[0m",
        };
        let full_status = if self.status_bar.is_empty() {
            mode_badge.to_string()
        } else {
            format!("{} {}", mode_badge, self.status_bar)
        };
        let full_status = match &self.update_notice {
            Some(notice) => format!("{} \x1b[90m│ ↻ {}\x1b[0m", full_status, notice),
            None => full_status,
        };
        let mut lines = wrap_text(&full_status, self.size.cols as usize);

        // Busy segment (spec §1/§2): spinner/phase/elapsed (elapsed
        // computed fresh at render time, so poll ticks visibly advance
        // both) plus, while a turn runs, the queued count and the
        // queue/steer hints.
        if self.busy || self.busy_activity.is_some() {
            let mut segments: Vec<String> = Vec::new();
            if let Some(busy) = &self.busy_activity {
                let busy_line = busy.format_status_line();
                if !busy_line.is_empty() {
                    segments.push(busy_line);
                }
            }
            if self.busy {
                if self.queued_count > 0 {
                    segments.push(format!("queued: {}", self.queued_count));
                }
                segments.push(if self.kitty_keyboard {
                    "Enter queue · Ctrl+Enter steer".to_string()
                } else {
                    "Enter queue · Alt+Enter steer".to_string()
                });
            }
            if !segments.is_empty() {
                let colored = format!("\x1b[36m{}\x1b[0m", segments.join(" · "));
                lines.extend(wrap_ansi_line(&colored, self.size.cols as usize));
            }
        }

        // Subagent running count badge.
        if let Ok(reg) = self.subagent_registry.read() {
            let running = reg.running_count();
            if running > 0 {
                let badge = format!("\x1b[35m│ subagents: {} running · Ctrl+B\x1b[0m", running);
                lines.push(badge);
            }
        }

        lines
    }

    /// Render the separator line with an optional centered scroll-to-bottom
    /// button. The tooltip is NOT rendered on this line; it is overlaid on
    /// the row above when hovered.
    fn render_separator_with_scroll_button(
        &self,
        show_button: bool,
    ) -> (String, Option<(u16, u16)>) {
        let cols = self.size.cols as usize;
        if !show_button {
            return (separator_line(cols), None);
        }
        let btn = if self.hover_scroll_bottom {
            "\x1b[1;38;2;24;16;40;48;2;248;208;44m ▼ \x1b[0m"
        } else {
            "\x1b[1;38;2;248;208;44;48;2;73;37;123m ▼ \x1b[0m"
        };
        let col_start = cols.saturating_sub(3) / 2;
        let col_end = (col_start + 3).min(cols);
        let left = format!("\x1b[90m{}\x1b[0m", "─".repeat(col_start));
        let right_space = cols.saturating_sub(col_end);
        let right = format!("\x1b[90m{}\x1b[0m", "─".repeat(right_space));
        let line = format!("{}{}{}", left, btn, right);
        (line, Some((col_start as u16, col_end as u16)))
    }

    /// Whether lines exist below the visible window while scrolled up.
    /// `status_len` is the status-line count before the `↓ new` row is
    /// appended, keeping the row accounting free of recursion.
    fn has_unseen_below(&self, status_len: usize) -> bool {
        if self.scroll_offset == 0 || self.transcript.is_empty() {
            return false;
        }
        let available = (self.size.rows as usize).saturating_sub(
            2 + self.prompt_lines().len()
                + status_len
                + self.panel_height()
                + self.plan_lines().len(),
        );
        self.banner_height() + self.wrapped_transcript().len() > available
    }

    fn prompt_lines(&self) -> Vec<String> {
        let cols = (self.size.cols as usize).max(1);
        let indent = " ".repeat(str_display_width(&self.prompt_label));
        let mut lines = Vec::new();
        for (i, segment) in self.input_buffer.split('\n').enumerate() {
            if i == 0 {
                lines.extend(wrap_chars(
                    &format!("{}{}", self.prompt_label, segment),
                    cols,
                ));
            } else {
                lines.extend(wrap_chars(&format!("{}{}", indent, segment), cols));
            }
        }
        lines
    }

    /// Which selection panel is currently active, if any.
    fn active_panel(&self) -> Option<PanelKind> {
        if !self.popup_items.is_empty() {
            Some(PanelKind::Popup)
        } else if self.command_palette_mode {
            Some(PanelKind::Palette)
        } else if !self.completion_candidates.is_empty() {
            Some(PanelKind::Completions)
        } else {
            None
        }
    }

    /// The rows backing the active selection panel.
    fn panel_rows(&self) -> Vec<PickerRow> {
        match self.active_panel() {
            Some(PanelKind::Popup) => self
                .popup_items
                .iter()
                .map(|item| PickerRow {
                    label: item.clone(),
                    description: String::new(),
                })
                .collect(),
            Some(PanelKind::Palette) => self
                .command_palette_matches
                .iter()
                .map(|spec| PickerRow {
                    label: spec.usage.to_string(),
                    description: spec.description.to_string(),
                })
                .collect(),
            Some(PanelKind::Completions) => self
                .completion_candidates
                .iter()
                .map(|cand| PickerRow {
                    label: cand.label.clone(),
                    description: cand.description.clone(),
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// Index of the selected row in the active panel.
    fn panel_selected(&self) -> usize {
        match self.active_panel() {
            Some(PanelKind::Popup) => self.popup_selected.unwrap_or(0),
            Some(PanelKind::Palette) => self.command_palette_selected,
            Some(PanelKind::Completions) => self.completion_selected,
            None => 0,
        }
    }

    /// Height (in rows) of the active selection panel, borders and footer
    /// included. `0` when no panel is active.
    fn panel_height(&self) -> usize {
        let rows = self.panel_rows();
        if rows.is_empty() {
            return 0;
        }
        let (_, count) = visible_window(self.panel_selected(), rows.len(), PICKER_MAX_VISIBLE);
        2 + count + 1
    }

    /// Height of the banner for this viewport's terminal size.
    pub fn banner_height(&self) -> usize {
        banner_height(self.size)
    }

    fn available_transcript_rows(&self) -> usize {
        // 2 zone separators (history|input, input|status). Banner scrolls
        // with the transcript, so it's not subtracted from available rows.
        (self.size.rows as usize).saturating_sub(
            2 + self.prompt_lines().len()
                + self.status_lines().len()
                + self.panel_height()
                + self.plan_lines().len(),
        )
    }

    fn wrapped_transcript(&self) -> Vec<String> {
        if let Some((cols, version, lines)) = self.wrapped_cache.borrow().as_ref() {
            if *cols == self.size.cols && *version == self.transcript_version {
                return lines.clone();
            }
        }
        let cols = self.size.cols;
        let lines: Vec<String> = self
            .transcript
            .iter()
            .enumerate()
            .flat_map(|(idx, entry)| render_entry_lines_at(entry, cols, idx))
            .collect();
        *self.wrapped_cache.borrow_mut() = Some((cols, self.transcript_version, lines.clone()));
        lines
    }

    /// Visible wrapped-line window `[start, end)` for the current scroll
    /// offset (shared by rendering and mouse hit-testing).
    fn visible_range(&self, total: usize) -> (usize, usize) {
        let available = self.available_transcript_rows();
        let max_scroll = total.saturating_sub(available);
        let effective = self.scroll_offset.min(max_scroll);
        let end = total.saturating_sub(effective);
        let start = end.saturating_sub(available);
        (start, end)
    }

    /// Map a screen (row, col) to content coordinates (wrapped line,
    /// body display col) when inside the transcript viewport. The banner
    /// is part of the content stream and scrolls with the transcript.
    fn content_pos(&self, row: u16, col: u16) -> Option<(usize, u16)> {
        let banner_rows = self.banner_height();
        let (start, end) = self.visible_range(banner_rows + self.wrapped_transcript().len());
        let c_idx = start + row as usize;
        if c_idx >= end || c_idx < banner_rows {
            return None;
        }
        Some((c_idx - banner_rows, col.saturating_sub(2)))
    }

    /// Plain-text content of the current selection (gutter excluded,
    /// ANSI stripped), or None when empty.
    pub fn selection_text(&self) -> Option<String> {
        let (sl, sc, el, ec) = self.selection.as_ref()?.normalized();
        let wrapped = self.wrapped_transcript();
        if sl >= wrapped.len() {
            return None;
        }
        let el = el.min(wrapped.len() - 1);
        let mut parts: Vec<String> = Vec::new();
        for (off, line) in wrapped[sl..=el].iter().enumerate() {
            let idx = sl + off;
            let plain = strip_ansi_codes(line);
            let from = if idx == sl { sc as usize + 2 } else { 2 };
            let to = if idx == el {
                ec as usize + 2
            } else {
                usize::MAX
            };
            parts.push(slice_display_cols(&plain, from, to).trim_end().to_string());
        }
        let text = parts.join("\n").trim_end().to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    /// Take text copied by a completed mouse selection (for OSC 52 emission).
    pub fn take_pending_copy(&mut self) -> Option<String> {
        self.pending_copy.take()
    }

    pub fn max_scroll_offset(&self) -> usize {
        (self.banner_height() + self.wrapped_transcript().len())
            .saturating_sub(self.available_transcript_rows())
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll_offset = self
            .scroll_offset
            .saturating_add(lines)
            .min(self.max_scroll_offset());
    }

    /// Mouse input: wheel scrolls (3 lines/notch); left-button drag over
    /// the transcript selects text (app-level selection, since full-frame
    /// redraws leave terminal-native selection unusable) and release
    /// copies it via OSC 52 (`pending_copy`). Returns true when the
    /// caller should redraw.
    pub fn handle_mouse_event(&mut self, event: crossterm::event::MouseEvent) -> bool {
        use crossterm::event::MouseButton;
        use crossterm::event::MouseEventKind;
        match event.kind {
            MouseEventKind::ScrollUp => {
                self.scroll_up(3);
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll_down(3);
                true
            }
            MouseEventKind::Moved => {
                let hovered = self.scroll_bottom_button_rect().is_some_and(|(r, c0, c1)| {
                    event.row == r && event.column >= c0 && event.column < c1
                });
                if hovered != self.hover_scroll_bottom {
                    self.hover_scroll_bottom = hovered;
                    true
                } else {
                    false
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // Check scroll-to-bottom button first
                if self.scroll_bottom_button_rect().is_some_and(|(r, c0, c1)| {
                    event.row == r && event.column >= c0 && event.column < c1
                }) {
                    self.scroll_to_bottom();
                    self.selection = None;
                    return true;
                }
                match self.content_pos(event.row, event.column) {
                    Some((line, col)) => {
                        self.selection = Some(SelectionRange {
                            start_line: line,
                            start_col: col,
                            end_line: line,
                            end_col: col,
                        });
                        true
                    }
                    None => {
                        let had = self.selection.is_some();
                        self.selection = None;
                        had
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let pos = self.content_pos(event.row, event.column);
                match (self.selection.as_mut(), pos) {
                    (Some(sel), Some((line, col))) => {
                        sel.end_line = line;
                        sel.end_col = col;
                        true
                    }
                    _ => false,
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.selection.is_some() => {
                if let Some(text) = self.selection_text() {
                    self.pending_copy = Some(text);
                }
                true
            }
            _ => false,
        }
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
        if self.scroll_offset == 0 {
            self.hover_scroll_bottom = false;
        }
    }

    /// Scroll to the bottom of the transcript.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
        self.hover_scroll_bottom = false;
    }

    /// Rebuild the transcript from persisted chat history.
    ///
    /// Rebuild the visible transcript from persisted history (resume).
    /// Reuses the live event formatting (tool-call previews, tool-result
    /// bodies) so a resumed view matches what the session showed before
    /// exit. System messages (the prompt) are skipped; user messages also
    /// repopulate editor recall. Leaves the view pinned to the bottom.
    pub fn rebuild_transcript_from_history(&mut self, history: &[hyperinfer_core::ChatMessage]) {
        self.clear_transcript();
        for msg in history {
            match msg.role {
                hyperinfer_core::MessageRole::System => {}
                hyperinfer_core::MessageRole::User => {
                    let idx = self.push_user(&msg.content);
                    self.mark_user_started(idx);
                    self.editor.push_history(msg.content.clone());
                }
                hyperinfer_core::MessageRole::Assistant => {
                    // Prose first, then tool calls — matches live AssistantResponse ordering
                    if !msg.content.trim().is_empty() {
                        self.push_entry(TranscriptKind::Assistant, &msg.content);
                    }
                    if let Some(tool_calls) = &msg.tool_calls {
                        for call in tool_calls {
                            self.push_entry(
                                TranscriptKind::ToolCall,
                                crate::cli::format_tool_call_preview(call),
                            );
                        }
                    }
                }
                hyperinfer_core::MessageRole::Tool => {
                    let name = msg.name.clone().unwrap_or_else(|| "tool".to_string());
                    let first = msg.content.lines().next().unwrap_or("").to_string();
                    self.push_entry(TranscriptKind::ToolResult, format!("{} → {}", name, first));
                }
            }
        }
        self.scroll_offset = 0;
    }

    /// Compute the screen rect of the scroll-to-bottom button for hit-testing.
    /// Returns None if the button is not currently visible.
    pub fn scroll_bottom_button_rect(&self) -> Option<(u16, u16, u16)> {
        if self.scroll_offset == 0 {
            return None;
        }
        let status_lines = self.status_lines();
        if !self.has_unseen_below(status_lines.len()) {
            return None;
        }
        let (start, end) =
            self.visible_range(self.banner_height() + self.wrapped_transcript().len());
        let sep1_row = (end - start) as u16;
        let cols = self.size.cols as usize;
        let col_start = (cols.saturating_sub(3) / 2) as u16;
        let col_end = ((col_start as usize + 3).min(cols)) as u16;
        Some((sep1_row, col_start, col_end))
    }

    /// Enter command palette mode with the given prefix.
    pub fn enter_command_palette(&mut self, prefix: &str) {
        self.command_palette_mode = true;
        self.command_palette_prefix = prefix.to_string();
        self.command_palette_selected = 0;
        self.command_palette_matches = filter_commands(prefix);
    }

    /// Exit command palette mode.
    pub fn exit_command_palette(&mut self) {
        self.command_palette_mode = false;
        self.command_palette_prefix.clear();
        self.command_palette_selected = 0;
        self.command_palette_matches.clear();
    }

    /// Update command palette matches based on prefix.
    pub fn update_command_palette(&mut self, prefix: &str) {
        self.command_palette_prefix = prefix.to_string();
        self.command_palette_selected = 0;
        self.command_palette_matches = filter_commands(prefix);
    }

    /// Move command palette selection up.
    pub fn command_palette_up(&mut self) {
        if self.command_palette_matches.is_empty() {
            return;
        }
        if self.command_palette_selected == 0 {
            self.command_palette_selected = self.command_palette_matches.len() - 1;
        } else {
            self.command_palette_selected -= 1;
        }
    }

    /// Move command palette selection down.
    pub fn command_palette_down(&mut self) {
        if self.command_palette_matches.is_empty() {
            return;
        }
        if self.command_palette_selected == self.command_palette_matches.len() - 1 {
            self.command_palette_selected = 0;
        } else {
            self.command_palette_selected += 1;
        }
    }

    /// Get the currently selected command from the palette.
    pub fn command_palette_selected_command(
        &self,
    ) -> Option<&'static crate::commands::SlashCommandSpec> {
        if self.command_palette_matches.is_empty() {
            return None;
        }
        Some(self.command_palette_matches[self.command_palette_selected])
    }

    /// Set the completion context (workspace root, models, etc.)
    pub fn set_completion_context(&mut self, ctx: crate::completions::CompletionContext) {
        self.completion_context = ctx;
    }

    /// Set the available models for completion
    /// Update the `Model: <name>` segment in `status_bar` while preserving any
    /// trailing segments (e.g. ` | Workspace: ... | Sandbox: ...`).
    pub fn set_status_bar_model(&mut self, model: &str) {
        if let Some(rest) = self.status_bar.strip_prefix("Model: ") {
            if let Some(sep_idx) = rest.find(" | ") {
                self.status_bar = format!("Model: {}{}", model, &rest[sep_idx..]);
            } else {
                self.status_bar = format!("Model: {}", model);
            }
        } else if self.status_bar.is_empty() {
            self.status_bar = format!("Model: {}", model);
        } else {
            self.status_bar = format!("Model: {} | {}", model, self.status_bar);
        }
    }

    pub fn set_completion_models(&mut self, models: Vec<String>) {
        self.completion_context.models = models;
    }

    /// Set the available skill names for `/skills` / `/docs` completion
    pub fn set_completion_skills(&mut self, skills: Vec<String>) {
        self.completion_context.skills = skills;
    }

    /// Set the one-line update notice shown dimmed on the status line.
    pub fn set_update_notice(&mut self, notice: String) {
        self.update_notice = Some(notice);
    }

    /// Clear all completion candidates
    pub fn clear_completions(&mut self) {
        self.completion_candidates.clear();
        self.completion_selected = 0;
    }

    /// Refresh completion candidates based on current input
    pub fn refresh_completions(&mut self) {
        let candidates = crate::completions::complete(
            &self.input_buffer,
            self.cursor_chars,
            &self.completion_context,
        );
        self.completion_candidates = candidates;
        if self.completion_candidates.is_empty() {
            self.completion_selected = 0;
        } else if self.completion_selected >= self.completion_candidates.len() {
            self.completion_selected = self.completion_candidates.len() - 1;
        }
    }

    /// Apply the currently selected completion candidate
    pub fn apply_selected_completion(&mut self) -> bool {
        let cand = match self
            .completion_candidates
            .get(self.completion_selected)
            .cloned()
        {
            Some(c) => c,
            None => return false,
        };
        let (new_input, new_cursor) =
            crate::completions::apply_completion(&self.input_buffer, &cand);
        self.editor.set_buffer(&new_input);
        self.editor.set_cursor_chars(new_cursor);
        self.sync_from_editor();

        if cand.value.ends_with(' ') || cand.value.ends_with('/') {
            self.refresh_completions();
        } else {
            self.clear_completions();
        }
        true
    }

    /// Compute the wrapped (row, col) position of the cursor within the prompt line.
    pub fn cursor_row_col(&self) -> (u16, u16) {
        let width = (self.size.cols as usize).max(1);
        let indent_width = str_display_width(&self.prompt_label).min(width.saturating_sub(1));
        let mut row = 0usize;
        let mut col = 0usize;
        for ch in self
            .prompt_label
            .chars()
            .chain(self.input_buffer.chars().take(self.cursor_chars))
        {
            if ch == '\n' {
                row += 1;
                col = indent_width;
                continue;
            }
            let w = char_display_width(ch);
            if col > 0 && col + w > width {
                row += 1;
                col = 0;
            }
            col += w;
            if col >= width {
                row += 1;
                col = 0;
            }
        }
        (row as u16, col as u16)
    }

    /// Compute the absolute terminal cursor position (0-based row, col) in the rendered frame.
    ///
    /// The cursor is anchored in the prompt input line, which sits below
    /// the history/input separator and above the input/status separator,
    /// so only the first separator is counted here.
    pub fn terminal_cursor_position(&self) -> (u16, u16) {
        let available = self.available_transcript_rows();
        let total = self.banner_height() + self.wrapped_transcript().len();
        let visible_count = total.min(available);
        let base_row = visible_count + 1;
        let (prompt_row, prompt_col) = self.cursor_row_col();
        let row =
            (base_row + prompt_row as usize).min(self.size.rows.saturating_sub(1) as usize) as u16;
        let col = prompt_col.min(self.size.cols.saturating_sub(1));
        (row, col)
    }

    /// Handle a bracketed-paste event: insert the pasted text as a single
    /// prompt (multi-line pastes become multi-line input, not multiple prompts).
    pub fn handle_paste(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.sync_to_editor();
        self.editor.insert_str(&normalized);
        self.sync_from_editor();
        self.selection = None;
        self.exit_command_palette();
        self.clear_popup();
        self.clear_completions();
    }

    /// Handle a key event, delegating to the line editor and managing popup/scroll state.
    pub fn handle_key_event(&mut self, key: KeyEvent) -> EditorAction {
        if key.kind == KeyEventKind::Release {
            return EditorAction::Continue;
        }
        // Any keypress dismisses the mouse-selection highlight (the copied
        // text is already on the clipboard via OSC 52).
        self.selection = None;
        self.sync_to_editor();

        // Pending interactive approval takes precedence over every other
        // key consumer (draft, palette, completions): character keys go to
        // the approval, not the draft (spec §5). Answering consumes the
        // pending request here; Ctrl-C leaves it for the loop to clear as
        // the turn unwinds.
        if self.pending_approval.is_some() {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            return match key.code {
                KeyCode::Char('c') if ctrl => EditorAction::CancelTurn,
                KeyCode::Char('y') | KeyCode::Char('Y') if !ctrl => {
                    self.pending_approval = None;
                    EditorAction::ApprovalAnswer(true)
                }
                KeyCode::Char('n') | KeyCode::Char('N') if !ctrl => {
                    self.pending_approval = None;
                    EditorAction::ApprovalAnswer(false)
                }
                KeyCode::Esc => {
                    self.pending_approval = None;
                    EditorAction::ApprovalAnswer(false)
                }
                _ => EditorAction::Continue,
            };
        }

        // Steer: Ctrl+Enter (kitty-enhanced: Enter+CONTROL), Alt+Enter
        // (ESC-prefixed, distinguishable in every legacy terminal), legacy
        // Ctrl+J (raw-mode byte 0x0A arrives as Char('j')+CONTROL; CSI-u
        // codepoint 10 arrives as Char('\n')), or F2 (function keys pass
        // through web terminals that swallow Ctrl/Alt+Enter chords).
        // Empty draft is a no-op.
        let is_steer_key = matches!(
            (key.code, key.modifiers.contains(KeyModifiers::CONTROL)),
            (KeyCode::Char('j'), true) | (KeyCode::Char('\n'), _)
        ) || (key.code == KeyCode::Enter
            && (key.modifiers.contains(KeyModifiers::CONTROL)
                || key.modifiers.contains(KeyModifiers::ALT)))
            || key.code == KeyCode::F(2);
        if is_steer_key {
            let draft = self.editor.buffer().to_string();
            if draft.is_empty() {
                if self.busy && self.queued_count > 0 {
                    return EditorAction::PromoteQueuedSteer;
                }
                return EditorAction::Continue;
            }
            self.editor.set_buffer(String::new());
            self.sync_from_editor();
            self.exit_command_palette();
            self.clear_popup();
            self.clear_completions();
            return EditorAction::Steer(draft);
        }

        // Busy-state cancel/shutdown (spec §6). Idle Ctrl-C/Ctrl-D keep
        // their existing editor/palette behavior below.
        if self.busy
            && key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return EditorAction::CancelTurn;
        }
        if self.busy
            && key.code == KeyCode::Char('d')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && self.editor.buffer().is_empty()
        {
            return EditorAction::Shutdown;
        }

        // Transcript scrolling
        match key.code {
            KeyCode::PageUp => {
                let lines = self.available_transcript_rows().saturating_sub(1).max(1);
                self.scroll_up(lines);
                return EditorAction::Redraw;
            }
            KeyCode::PageDown => {
                let lines = self.available_transcript_rows().saturating_sub(1).max(1);
                self.scroll_down(lines);
                return EditorAction::Redraw;
            }
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_up(1);
                return EditorAction::Redraw;
            }
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_down(1);
                return EditorAction::Redraw;
            }
            KeyCode::End
                if key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
                ) || (self.scroll_offset > 0 && self.editor.buffer().is_empty()) =>
            {
                self.scroll_to_bottom();
                return EditorAction::Redraw;
            }
            KeyCode::Down if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_to_bottom();
                return EditorAction::Redraw;
            }
            _ => {}
        }

        // Command palette navigation & selection
        if self.command_palette_mode {
            match key.code {
                KeyCode::Up => {
                    self.command_palette_up();
                    return EditorAction::Redraw;
                }
                KeyCode::Down => {
                    self.command_palette_down();
                    return EditorAction::Redraw;
                }
                KeyCode::Esc => {
                    self.exit_command_palette();
                    return EditorAction::Redraw;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.exit_command_palette();
                    return EditorAction::Redraw;
                }
                KeyCode::Enter => {
                    if let Some(cmd) = self.command_palette_selected_command() {
                        let line = format!("/{}", cmd.name);
                        self.exit_command_palette();
                        self.editor.push_history(line.clone());
                        self.editor.set_buffer(String::new());
                        self.sync_from_editor();
                        self.clear_popup();
                        self.scroll_offset = 0;
                        return EditorAction::Submit(line);
                    }
                }
                KeyCode::Tab => {
                    if let Some(cmd) = self.command_palette_selected_command() {
                        let takes_args = cmd.usage.contains('[');
                        let completed = if takes_args {
                            format!("/{} ", cmd.name)
                        } else {
                            format!("/{}", cmd.name)
                        };
                        self.editor.set_buffer(completed);
                        self.sync_from_editor();
                        self.exit_command_palette();
                        if takes_args {
                            self.refresh_completions();
                        }
                        return EditorAction::Redraw;
                    }
                }
                KeyCode::Char(' ') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.exit_command_palette();
                }
                _ => {}
            }
        }

        // Popup navigation
        if !self.popup_items.is_empty() {
            match key.code {
                KeyCode::Up => {
                    let len = self.popup_items.len();
                    self.popup_selected = Some(match self.popup_selected {
                        Some(0) | None => len - 1,
                        Some(idx) => (idx.min(len - 1)).saturating_sub(1),
                    });
                    return EditorAction::Redraw;
                }
                KeyCode::Down => {
                    let len = self.popup_items.len();
                    self.popup_selected = Some(match self.popup_selected {
                        None => 0,
                        Some(idx) if idx + 1 >= len => 0,
                        Some(idx) => idx + 1,
                    });
                    return EditorAction::Redraw;
                }
                KeyCode::Esc => {
                    self.clear_popup();
                    return EditorAction::Redraw;
                }
                KeyCode::Tab | KeyCode::Enter => {
                    if let Some(item) = self
                        .popup_selected
                        .and_then(|idx| self.popup_items.get(idx))
                        .cloned()
                    {
                        self.editor.set_buffer(item);
                        self.clear_popup();
                        self.sync_from_editor();
                        return EditorAction::Redraw;
                    }
                }
                _ => {}
            }
        }

        // Completion navigation (when no popup and not in command palette)
        if self.popup_items.is_empty()
            && !self.command_palette_mode
            && !self.completion_candidates.is_empty()
        {
            match key.code {
                KeyCode::Up => {
                    let len = self.completion_candidates.len();
                    if self.completion_selected == 0 {
                        self.completion_selected = len - 1;
                    } else {
                        self.completion_selected -= 1;
                    }
                    return EditorAction::Redraw;
                }
                KeyCode::Down => {
                    let len = self.completion_candidates.len();
                    if self.completion_selected == len - 1 {
                        self.completion_selected = 0;
                    } else {
                        self.completion_selected += 1;
                    }
                    return EditorAction::Redraw;
                }
                KeyCode::Esc => {
                    self.clear_completions();
                    return EditorAction::Redraw;
                }
                KeyCode::Tab | KeyCode::Enter => {
                    self.apply_selected_completion();
                    return EditorAction::Redraw;
                }
                _ => {}
            }
        }

        // Ctrl+B toggles the subagent sidebar (always available).
        if key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.subagent_panel.toggle();
            return EditorAction::Redraw;
        }

        // Subagent inspector scroll/navigation takes priority when open.
        if self.subagent_panel.inspected_id.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.subagent_panel.close_inspector();
                    return EditorAction::Redraw;
                }
                KeyCode::Up | KeyCode::PageUp => {
                    let lines = if key.code == KeyCode::PageUp {
                        self.available_transcript_rows().saturating_sub(1).max(1)
                    } else {
                        1
                    };
                    self.subagent_panel.scroll_up(lines);
                    return EditorAction::Redraw;
                }
                KeyCode::Down | KeyCode::PageDown => {
                    let lines = if key.code == KeyCode::PageDown {
                        self.available_transcript_rows().saturating_sub(1).max(1)
                    } else {
                        1
                    };
                    let max_scroll = {
                        let entry = self.subagent_panel.inspected_id.as_deref().and_then(|id| {
                            self.subagent_registry
                                .read()
                                .ok()
                                .and_then(|reg| reg.get(id))
                        });
                        entry
                            .map(|entry| {
                                let max_rows = (self.size.rows as usize).saturating_sub(4).max(3);
                                crate::tui_subagents::inspector_max_scroll(
                                    &entry,
                                    self.size.cols as usize,
                                    max_rows,
                                )
                            })
                            .unwrap_or(0)
                    };
                    self.subagent_panel.scroll_down_clamped(lines, max_scroll);
                    return EditorAction::Redraw;
                }
                _ => {}
            }
        }

        // Subagent sidebar navigation when visible and not inspecting.
        if self.subagent_panel.visible
            && self.subagent_panel.inspected_id.is_none()
            && self.input_buffer.is_empty()
            && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter)
        {
            if let Ok(reg) = self.subagent_registry.read() {
                let entries = reg.entries();
                if !entries.is_empty() {
                    match key.code {
                        KeyCode::Up => {
                            self.subagent_panel.select_prev(entries.len());
                            return EditorAction::Redraw;
                        }
                        KeyCode::Down => {
                            self.subagent_panel.select_next(entries.len());
                            return EditorAction::Redraw;
                        }
                        KeyCode::Enter => {
                            self.subagent_panel.open_selected(entries);
                            return EditorAction::Redraw;
                        }
                        _ => {}
                    }
                }
            }
        }

        // Esc cancels the running turn (tool, stream, or subagent wait). Open
        // overlays (palette, popup, completions) consume Esc above, so this
        // only fires when nothing else is open.
        if self.busy && key.code == KeyCode::Esc {
            return EditorAction::CancelTurn;
        }

        // Mode cycling: Shift+Tab always, Tab on empty buffer (when no popup/completion open)
        if key.code == KeyCode::BackTab {
            return EditorAction::CycleMode;
        }
        if key.code == KeyCode::Tab
            && !key.modifiers.contains(KeyModifiers::SHIFT)
            && self.popup_items.is_empty()
            && !self.command_palette_mode
            && self.completion_candidates.is_empty()
            && self.input_buffer.is_empty()
        {
            return EditorAction::CycleMode;
        }

        // Tab-triggered completion refresh (when no candidates yet and buffer is non-empty)
        if self.popup_items.is_empty()
            && !self.command_palette_mode
            && self.completion_candidates.is_empty()
            && key.code == KeyCode::Tab
        {
            self.refresh_completions();
            if self.completion_candidates.len() == 1 {
                self.apply_selected_completion();
            }
            if !self.completion_candidates.is_empty() {
                return EditorAction::Redraw;
            }
        }

        // Delegate to line editor
        let action = self.editor.handle_key(key);
        self.sync_from_editor();

        if self.command_palette_mode {
            if !self.input_buffer.starts_with('/') || self.input_buffer.contains(' ') {
                self.exit_command_palette();
            } else {
                let prefix = self.input_buffer[1..].to_string();
                self.update_command_palette(&prefix);
            }
        } else if key.code == KeyCode::Char('/')
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && self.input_buffer == "/"
        {
            self.enter_command_palette("");
        }

        // Trigger completion refresh when typing in relevant contexts
        if !self.command_palette_mode && self.popup_items.is_empty() {
            let chars: Vec<char> = self.input_buffer.chars().collect();
            let in_at_token = {
                let mut token_start = self.cursor_chars;
                while token_start > 0 && !chars[token_start - 1].is_whitespace() {
                    token_start -= 1;
                }
                let token: String = chars[token_start..self.cursor_chars].iter().collect();
                token.starts_with('@')
            };
            let in_slash_args = self.input_buffer.trim_start().starts_with('/')
                && self.input_buffer.trim_start().contains(' ');

            if in_at_token || in_slash_args {
                self.refresh_completions();
            } else {
                self.clear_completions();
            }
        }

        match &action {
            EditorAction::Submit(_) => {
                self.exit_command_palette();
                self.clear_popup();
                self.clear_completions();
                self.scroll_offset = 0;
            }
            EditorAction::Redraw
                if key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.exit_command_palette();
                self.clear_popup();
                self.clear_completions();
            }
            _ => {}
        }

        action
    }

    /// Render the full viewport frame.
    ///
    /// Layout order: banner, transcript (history), a dim separator, the
    /// prompt input line, a second dim separator, the status strip (mode +
    /// model/workspace/sandbox, plus any update notice), then the active
    /// selection panel at the bottom, agy-style.
    pub fn render_frame(&self) -> String {
        let mut out = String::new();

        let banner_str = render_banner_frame(&self.title, self.size, self.banner_anim_frame);
        let banner_lines: Vec<&str> = banner_str.lines().collect();
        let banner_rows = banner_lines.len();

        let wrapped_transcript = self.wrapped_transcript();
        let (start, end) = self.visible_range(banner_rows + wrapped_transcript.len());
        let selection = self.selection.map(|s| s.normalized());

        // Collect visible content lines first so we can overlay the tooltip
        // on the row above the scroll button.
        let mut visible_lines: Vec<String> = Vec::new();
        for c_idx in start..end {
            if let Some(banner_line) = banner_lines.get(c_idx) {
                visible_lines.push(banner_line.to_string());
            } else {
                let idx = c_idx - banner_rows;
                let line = &wrapped_transcript[idx];
                let rendered = match selection {
                    Some((sl, sc, el, ec)) if idx >= sl && idx <= el && !(sl == el && sc == ec) => {
                        let from = if idx == sl { sc as usize + 2 } else { 2 };
                        let to = if idx == el {
                            ec as usize + 2
                        } else {
                            usize::MAX
                        };
                        highlight_segment(line, from, to)
                    }
                    _ => line.clone(),
                };
                // Safety: never leak an open SGR (bold/underline/bg) onto the
                // separator line below, even for lines sliced mid-span.
                if rendered.contains('\x1b') {
                    visible_lines.push(format!("{}\x1b[0m", rendered));
                } else {
                    visible_lines.push(rendered);
                }
            }
        }

        // Compute scroll button state before rendering separators.
        let status_lines = self.status_lines();
        let show_scroll_btn = self.has_unseen_below(status_lines.len());

        // Overlay tooltip on the row above the scroll button when hovered.
        if show_scroll_btn && self.hover_scroll_bottom {
            if let Some(last_row) = visible_lines.last_mut() {
                let cols = self.size.cols as usize;
                let tip = " scroll to bottom (Ctrl+End) ";
                let tip_str = if str_display_width(tip) > cols {
                    truncate_to_width(tip, cols)
                } else {
                    tip.to_string()
                };
                let tip_w = str_display_width(&tip_str);
                let tip_start = cols.saturating_sub(tip_w) / 2;
                let tip_end = (tip_start + tip_w).min(cols);
                let badge = format!("\x1b[38;2;226;232;240;48;2;45;36;72m{}\x1b[0m", tip_str);
                *last_row = overlay_ansi_badge(last_row, &badge, tip_start, tip_end);
            }
        }

        // Emit visible content lines.
        for line in &visible_lines {
            out.push_str(line);
            out.push('\n');
        }

        // Pinned live execution plan panel above the input separator.
        let plan_lines = self.plan_lines();
        for line in &plan_lines {
            out.push_str(line);
            out.push('\n');
        }

        // Separator 1: history above, command input below (scroll button here).
        let (sep1, btn_cols) = self.render_separator_with_scroll_button(show_scroll_btn);
        out.push_str(&sep1);
        out.push('\n');

        let sep1_row = (visible_lines.len() + plan_lines.len()) as u16;
        *self.scroll_bottom_button_rect.borrow_mut() = btn_cols.map(|(c0, c1)| (sep1_row, c0, c1));

        // Prompt input line, with the `>` marker in theme yellow.
        let prompt_lines = self.prompt_lines();
        for (i, line) in prompt_lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            if i == 0 {
                if let Some(rest) = line.strip_prefix(self.prompt_label.as_str()) {
                    out.push_str("\x1b[1;33m");
                    out.push_str(&self.prompt_label);
                    out.push_str("\x1b[0m");
                    out.push_str(rest);
                    continue;
                }
            }
            out.push_str(line);
        }

        // Separator 2: command input above, status strip below (plain).
        out.push('\n');
        out.push_str(&separator_line(self.size.cols as usize));
        out.push('\n');

        for (i, line) in status_lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }

        // Subagent inspector (full view when drilling in).
        // Release the registry read lock immediately after cloning the selected
        // entry so wrapping/rendering never stalls live child writers.
        if let Some(ref inspected_id) = self.subagent_panel.inspected_id {
            let snapshot = self
                .subagent_registry
                .read()
                .ok()
                .and_then(|reg| reg.get(inspected_id));
            if let Some(entry) = snapshot {
                let max_rows = (self.size.rows as usize).saturating_sub(4).max(3);
                let inspector_lines = crate::tui_subagents::render_subagent_inspector_window(
                    &entry,
                    self.size.cols as usize,
                    max_rows,
                    self.subagent_panel.inspector_scroll,
                );
                out.push('\n');
                for line in &inspector_lines {
                    out.push_str(line);
                    out.push('\n');
                }
            } else {
                out.push('\n');
                out.push_str(&truncate_to_width(
                    "Subagent transcript no longer retained (Esc back)",
                    self.size.cols as usize,
                ));
                out.push('\n');
            }
        }
        // Subagent sidebar (when visible but not inspecting).
        else if self.subagent_panel.visible {
            if let Ok(reg) = self.subagent_registry.read() {
                let entries = reg.entries();
                let max_rows = (self.size.rows as usize / 2).max(4);
                let sidebar_lines = crate::tui_subagents::render_subagent_sidebar_window(
                    entries,
                    self.subagent_panel.selected_index,
                    self.size.cols as usize,
                    max_rows,
                );
                out.push('\n');
                for line in &sidebar_lines {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }

        // Selection panel beneath the status strip.
        if let Some(kind) = self.active_panel() {
            let title = match kind {
                PanelKind::Popup => "select",
                PanelKind::Palette => "commands",
                PanelKind::Completions => "completions",
            };
            let rows = self.panel_rows();
            let panel = render_selection_panel(
                title,
                &rows,
                self.panel_selected(),
                self.size.cols as usize,
            );
            if !panel.is_empty() {
                out.push('\n');
                for line in &panel {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }

        out
    }
}

/// Which selection panel is currently active in the viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Popup,
    Palette,
    Completions,
}

/// Build a synchronized, flicker-free draw sequence for a full-frame
/// redraw. Uses DEC synchronized output (`?2026h/l`) so the terminal
/// buffers the entire frame before painting, and avoids the expensive
/// full-screen clear (`\x1b[2J`) that causes visible flicker.
fn format_draw_sequence(frame: &str, cur_row: u16, cur_col: u16) -> String {
    let mut seq = String::from("\x1b[?2026h\x1b[?25l\x1b[H");
    for (i, line) in frame.split('\n').enumerate() {
        if i > 0 {
            seq.push_str("\r\n");
        }
        seq.push_str(line);
        seq.push_str("\x1b[K");
    }
    seq.push_str("\x1b[J");
    seq.push_str(&format!(
        "\x1b[{};{}H\x1b[?25h\x1b[?2026l",
        cur_row + 1,
        cur_col + 1
    ));
    seq
}

/// Draw the full viewport frame and park the cursor in the prompt.
pub fn draw_viewport(viewport: &TuiViewport) {
    let frame = viewport.render_frame();
    let (cur_row, cur_col) = viewport.terminal_cursor_position();
    let seq = format_draw_sequence(&frame, cur_row, cur_col);
    let mut stdout = io::stdout();
    let _ = stdout.write_all(seq.as_bytes());
    let _ = stdout.flush();
}

/// Pure-ish state machine for the unified loop (spec §1): maps
/// `EditorAction`s to `UiCmd`s and `UiUpdate`s to viewport operations.
/// Extracted from `run_tui_loop` so the queue/steer/approval transitions
/// are unit-testable without a terminal. `handle_action`/`apply_update`
/// return `true` when the loop should exit.
pub struct UiLoopState {
    queued_count: usize,
    live_assistant: Option<usize>,
    streamed_any: bool,
    turn_completed: bool,
    /// Answer channel for the currently displayed approval request; the
    /// viewport's `PendingApproval` is only the display/key layer.
    pub pending_responder: Option<tokio::sync::oneshot::Sender<bool>>,
}

impl Default for UiLoopState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiLoopState {
    pub fn new() -> Self {
        Self {
            queued_count: 0,
            live_assistant: None,
            streamed_any: false,
            turn_completed: false,
            pending_responder: None,
        }
    }

    pub fn queued_count(&self) -> usize {
        self.queued_count
    }

    fn submit_prompt(
        &mut self,
        viewport: &mut TuiViewport,
        line: &str,
        cmd_tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>,
    ) {
        let text = line.trim();
        if text.is_empty() {
            return;
        }
        viewport.push_user(text.to_string());
        if viewport.busy {
            self.queued_count += 1;
        } else {
            viewport.set_turn_running(true);
        }
        viewport.queued_count = self.queued_count;
        let _ = cmd_tx.send(UiCmd::Prompt(text.to_string()));
    }

    /// Handle a key action from `TuiViewport::handle_key_event`.
    /// Returns `true` when the loop should exit.
    pub fn handle_action(
        &mut self,
        viewport: &mut TuiViewport,
        action: EditorAction,
        cmd_tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>,
    ) -> bool {
        match action {
            EditorAction::Submit(line) => {
                self.submit_prompt(viewport, &line, cmd_tx);
                false
            }
            EditorAction::Steer(text) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    return false;
                }
                if viewport.busy {
                    let _ = cmd_tx.send(UiCmd::Steer(text.clone()));
                    viewport.push_entry(TranscriptKind::Steer, text);
                } else {
                    // Idle Ctrl+Enter is a normal submission (spec §7).
                    self.submit_prompt(viewport, &text, cmd_tx);
                }
                false
            }
            EditorAction::ApprovalAnswer(approved) => {
                viewport.set_pending_approval(None);
                if let Some(responder) = self.pending_responder.take() {
                    let _ = responder.send(approved);
                }
                false
            }
            EditorAction::CancelTurn => {
                // Clear pending approval (idempotent; the key handler
                // left it for the loop), drop the responder so the agent
                // resolves deny, and reset palette/popup state so it
                // cannot go stale. The draft is preserved.
                viewport.set_pending_approval(None);
                self.pending_responder = None;
                viewport.exit_command_palette();
                viewport.clear_popup();
                viewport.clear_completions();
                let _ = cmd_tx.send(UiCmd::CancelTurn);
                false
            }
            EditorAction::CycleMode => {
                let next = next_approval_mode(viewport);
                viewport.set_approval_mode(next);
                let _ = cmd_tx.send(UiCmd::SetApprovalMode(next));
                false
            }
            EditorAction::Shutdown | EditorAction::Eof => {
                let _ = cmd_tx.send(UiCmd::Shutdown);
                true
            }
            EditorAction::PromoteQueuedSteer => {
                if viewport.busy && self.queued_count > 0 {
                    self.queued_count -= 1;
                    viewport.queued_count = self.queued_count;
                    viewport.promote_first_queued_to_steer();
                    let _ = cmd_tx.send(UiCmd::PromoteQueuedToSteer);
                }
                false
            }
            EditorAction::Redraw | EditorAction::Continue => false,
        }
    }

    fn finalize_live(&mut self, viewport: &mut TuiViewport, interrupted: bool) {
        if let Some(idx) = self.live_assistant.take() {
            if interrupted {
                let empty = viewport
                    .transcript
                    .get(idx)
                    .map(|e| e.source.trim().is_empty())
                    .unwrap_or(true);
                if !empty {
                    viewport.append_assistant_delta(idx, " (interrupted)");
                }
            }
            viewport.finalize_assistant(idx);
        }
    }

    /// Apply one update from the agent task. Returns `true` when the
    /// loop should exit (`/quit` executed).
    pub fn apply_update(&mut self, viewport: &mut TuiViewport, update: UiUpdate) -> bool {
        match update {
            UiUpdate::PromptStarted(prompt) => {
                self.live_assistant = None;
                self.streamed_any = false;
                self.turn_completed = false;
                let needle = prompt.trim();
                let idx = viewport
                    .transcript
                    .iter()
                    .position(|e| {
                        matches!(e.kind, TranscriptKind::User)
                            && e.queued
                            && e.source.trim() == needle
                    })
                    .or_else(|| {
                        viewport
                            .transcript
                            .iter()
                            .position(|e| matches!(e.kind, TranscriptKind::User) && e.queued)
                    });
                if let Some(idx) = idx {
                    viewport.mark_user_started(idx);
                }
                viewport.set_turn_running(true);
                false
            }
            UiUpdate::Agent(event) => {
                self.apply_agent_event(viewport, event);
                false
            }
            UiUpdate::System(text) => {
                viewport.push_entry(TranscriptKind::System, text);
                false
            }
            UiUpdate::Error(text) => {
                viewport.push_entry(TranscriptKind::Error, text);
                false
            }
            UiUpdate::ClearTranscript => {
                viewport.clear_transcript();
                self.live_assistant = None;
                false
            }
            UiUpdate::RebuildTranscript { messages } => {
                viewport.rebuild_transcript_from_history(&messages);
                self.live_assistant = None;
                false
            }
            UiUpdate::ApprovalModeChanged(mode) => {
                viewport.set_approval_mode(mode);
                false
            }
            UiUpdate::ApprovalRequest(req) => {
                let display = match req.kind {
                    ApprovalRequestKind::Approval => {
                        if req.reason.is_empty() {
                            format!("⚠ Approval required: {} [y/N]", req.preview)
                        } else {
                            format!(
                                "⚠ Approval required: {} ({}) [y/N]",
                                req.preview, req.reason
                            )
                        }
                    }
                    ApprovalRequestKind::Confirm => format!("⚠ {} [y/N]", req.preview),
                };
                viewport.push_entry(TranscriptKind::System, display);
                // Dropping a previous responder resolves it deny.
                self.pending_responder = Some(req.respond_to);
                viewport.set_pending_approval(Some(PendingApproval {
                    preview: req.preview,
                    reason: req.reason,
                }));
                false
            }
            UiUpdate::ModelsUpdated(models) => {
                viewport.set_completion_models(models);
                false
            }
            UiUpdate::ModelChanged(model) => {
                viewport.set_status_bar_model(&model);
                false
            }
            UiUpdate::UpdateNotice(notice) => {
                viewport.set_update_notice(notice);
                false
            }
            UiUpdate::TurnFinished { should_exit } => {
                self.finalize_live(viewport, !self.turn_completed);
                self.streamed_any = false;
                self.turn_completed = false;
                // A turn unwind always clears any pending approval display
                // (e.g. Ctrl-C raced the agent's approval await), whatever
                // follows (exit, queued prompt, or idle).
                viewport.set_pending_approval(None);
                self.pending_responder = None;
                if should_exit {
                    // Queue behind /quit is discarded with the session.
                    viewport.queued_count = 0;
                    viewport.set_turn_running(false);
                } else if self.queued_count > 0 {
                    // Next queued prompt auto-starts (PromptStarted follows).
                    self.queued_count -= 1;
                    viewport.queued_count = self.queued_count;
                } else {
                    viewport.set_turn_running(false);
                }
                should_exit
            }
        }
    }

    fn apply_agent_event(&mut self, viewport: &mut TuiViewport, event: AgentEvent) {
        match event {
            AgentEvent::TurnStarted { .. } | AgentEvent::ToolStarted { .. } => {
                // PromptStarted already marked the user entry; tool-call
                // previews enter via AssistantResponse (ToolStarted's
                // RunningTool phase arrives as PhaseChanged).
            }
            AgentEvent::PhaseChanged { phase, detail } => {
                if matches!(phase, AgentPhase::Idle) {
                    viewport.clear_busy_activity();
                } else {
                    viewport.set_turn_running(true);
                    viewport.set_busy_activity(phase, detail);
                }
            }
            AgentEvent::StepStarted { step } => {
                viewport.push_entry(TranscriptKind::Step, format!("── Step {} ──", step));
            }
            AgentEvent::AssistantDelta { text } => {
                let idx = match self.live_assistant {
                    Some(idx) => idx,
                    None => {
                        let idx = viewport.begin_assistant();
                        self.live_assistant = Some(idx);
                        idx
                    }
                };
                viewport.append_assistant_delta(idx, text);
                self.streamed_any = true;
            }
            AgentEvent::AssistantResponse {
                content,
                tool_calls,
            } => {
                if tool_calls.is_empty() {
                    if let Some(idx) = self.live_assistant.take() {
                        viewport.finalize_assistant(idx);
                        self.streamed_any = true;
                    } else if !content.trim().is_empty() {
                        viewport.push_entry(TranscriptKind::Assistant, content);
                        self.streamed_any = true;
                    }
                } else {
                    if let Some(idx) = self.live_assistant.take() {
                        viewport.finalize_assistant(idx);
                    } else if !content.trim().is_empty() {
                        viewport.push_entry(TranscriptKind::Assistant, content);
                    }
                    for call in &tool_calls {
                        viewport.push_entry(
                            TranscriptKind::ToolCall,
                            crate::cli::format_tool_call_preview(call),
                        );
                    }
                }
            }
            AgentEvent::ToolApprovalChecked {
                tool_call,
                reason,
                approved,
            } => {
                let body = if approved {
                    format!("Approved `{}` ({})", tool_call.name, reason)
                } else {
                    format!("✗ Denied `{}` ({})", tool_call.name, reason)
                };
                viewport.push_entry(TranscriptKind::ToolResult, body);
            }
            AgentEvent::ToolExecuted { tool_call, output } => {
                let first = output.content.lines().next().unwrap_or("");
                let total = output.content.lines().count();
                let body = if output.is_error {
                    format!("✗ {} failed: {}", tool_call.name, first)
                } else if total > 1 {
                    format!("{} → {} (+{} more lines)", tool_call.name, first, total - 1)
                } else {
                    format!("{} → {}", tool_call.name, first)
                };
                viewport.push_entry(TranscriptKind::ToolResult, body);
            }
            AgentEvent::ContextCompacted {
                tokens_before,
                tokens_after,
            } => {
                viewport.push_entry(
                    TranscriptKind::System,
                    format!(
                        "⚡ Context compacted: ~{} tokens → ~{} tokens",
                        tokens_before, tokens_after
                    ),
                );
            }
            AgentEvent::TurnCompleted {
                final_response,
                steps_taken,
                total_usage,
            } => {
                self.turn_completed = true;
                if let Some(idx) = self.live_assistant.take() {
                    viewport.finalize_assistant(idx);
                } else if !self.streamed_any && !final_response.trim().is_empty() {
                    viewport.push_entry(TranscriptKind::Assistant, final_response);
                }
                viewport.push_entry(
                    TranscriptKind::System,
                    format!(
                        "[Turn finished: {} step(s), {} in / {} out tokens]",
                        steps_taken, total_usage.input_tokens, total_usage.output_tokens
                    ),
                );
            }
            AgentEvent::CostLimitExceeded {
                current_cost_usd,
                max_cost_usd,
            } => {
                viewport.push_entry(
                    TranscriptKind::Error,
                    format!(
                        "⚠ Cost limit reached: ${:.4} / ${:.4}",
                        current_cost_usd, max_cost_usd
                    ),
                );
            }
            AgentEvent::VerificationGatesCompleted {
                results,
                all_passed,
            } => {
                if all_passed {
                    viewport.push_entry(
                        TranscriptKind::System,
                        format!("✓ All {} verification gate(s) passed", results.len()),
                    );
                } else {
                    let failed = results.iter().filter(|g| !g.passed).count();
                    viewport.push_entry(
                        TranscriptKind::Error,
                        format!(
                            "✗ {} of {} verification gate(s) failed",
                            failed,
                            results.len()
                        ),
                    );
                }
            }
            AgentEvent::SteerApplied { .. } => {
                // The steer entry was pushed when the user steered.
            }
            AgentEvent::SteerDiscarded { count } => {
                viewport.push_entry(
                    TranscriptKind::Steer,
                    format!("{} steering message(s) discarded", count),
                );
            }
            AgentEvent::SubagentStarted {
                role,
                profile,
                model,
                ..
            } => {
                viewport.push_entry(
                    TranscriptKind::System,
                    format!("🤖 Subagent started: {} ({:?}, {})", role, profile, model),
                );
            }
            AgentEvent::SubagentCompleted {
                role,
                profile: _,
                steps_taken,
                is_error,
                ..
            } => {
                let status = if is_error { "failed" } else { "completed" };
                viewport.push_entry(
                    TranscriptKind::System,
                    format!("🤖 Subagent {} {}: {} steps", role, status, steps_taken),
                );
            }
            AgentEvent::PlanUpdated {
                explanation,
                steps,
                plan_revision,
            } => {
                viewport.set_plan_state(Some(crate::plan::PlanState {
                    explanation,
                    steps,
                    plan_revision,
                }));
            }
        }
    }
}

/// Build → Plan → Chat → Build (restores the remembered build mode).
fn next_approval_mode(viewport: &TuiViewport) -> ApprovalMode {
    match viewport.approval_mode {
        ApprovalMode::AutoApprove
        | ApprovalMode::SmartSandbox
        | ApprovalMode::ApproveMutations
        | ApprovalMode::ApproveAll => ApprovalMode::Plan,
        ApprovalMode::Plan => ApprovalMode::ChatOnly,
        ApprovalMode::ChatOnly => viewport.build_approval_mode,
    }
}

/// Unified poll loop (spec §1): owns raw mode + kitty enhancement for the
/// whole session; polls keys every 50ms, drains agent updates, ticks the
/// busy spinner, and redraws on change. Returns when the session ends
/// (`/quit` executed, EOF/Shutdown, or the agent channel closes); the
/// guards drop here, popping enhancement on every exit path.
pub fn run_tui_loop(
    viewport: &mut TuiViewport,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<UiCmd>,
    mut update_rx: tokio::sync::mpsc::UnboundedReceiver<UiUpdate>,
) -> io::Result<()> {
    let _raw_guard = RawModeGuard::enter()?;
    let _enhancement_guard = KeyboardEnhancementGuard::enter();
    viewport.kitty_keyboard = _enhancement_guard.is_pushed();
    let _mouse_guard = MouseCaptureGuard::enter();
    let _paste_guard = BracketedPasteGuard::enter();
    viewport.sync_to_editor();
    let mut state = UiLoopState::new();
    draw_viewport(viewport);

    loop {
        // Drain pending updates before blocking on keys.
        let mut dirty = false;
        loop {
            match update_rx.try_recv() {
                Ok(update) => {
                    dirty = true;
                    if state.apply_update(viewport, update) {
                        return Ok(());
                    }
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if dirty {
            viewport.tick_activity();
            draw_viewport(viewport);
        }

        let animating = viewport.banner_anim_frame < crate::tui_banner::FINAL_BANNER_FRAME;
        let poll_dur = if animating {
            crate::tui_banner::BANNER_FRAME_DURATION
        } else {
            Duration::from_millis(50)
        };

        if event::poll(poll_dur)? {
            match event::read()? {
                Event::Resize(cols, rows) => {
                    viewport.on_resize(cols, rows);
                    draw_viewport(viewport);
                }
                Event::Key(key) => {
                    if animating {
                        viewport.banner_anim_frame = crate::tui_banner::FINAL_BANNER_FRAME;
                    }
                    let action = viewport.handle_key_event(key);
                    let exit = state.handle_action(viewport, action, &cmd_tx);
                    draw_viewport(viewport);
                    if exit {
                        return Ok(());
                    }
                }
                Event::Mouse(mouse) if viewport.handle_mouse_event(mouse) => {
                    draw_viewport(viewport);
                    // Copy-on-release: emit OSC 52 so the terminal puts the
                    // selection on the system clipboard (modern TUIs do
                    // this instead of breaking native selection entirely).
                    if let Some(text) = viewport.take_pending_copy() {
                        let _ = write!(io::stdout(), "{}", osc52_sequence(&text));
                        let _ = io::stdout().flush();
                    }
                }
                Event::Paste(text) => {
                    if animating {
                        viewport.banner_anim_frame = crate::tui_banner::FINAL_BANNER_FRAME;
                    }
                    viewport.handle_paste(&text);
                    draw_viewport(viewport);
                }
                _ => {}
            }
        } else if animating || viewport.busy {
            if animating {
                viewport.banner_anim_frame += 1;
            }
            if viewport.busy {
                viewport.tick_activity();
            }
            draw_viewport(viewport);
        }
    }
}

/// Live activity state for rendering spinner + phase + elapsed time.
pub struct LiveActivityState {
    pub phase: AgentPhase,
    pub detail: Option<String>,
    pub started_at: Instant,
    pub frame: usize,
}

impl LiveActivityState {
    pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

    pub fn new() -> Self {
        Self {
            phase: AgentPhase::Idle,
            detail: None,
            started_at: Instant::now(),
            frame: 0,
        }
    }

    pub fn set_phase(&mut self, phase: AgentPhase, detail: Option<String>) {
        let changed = self.phase != phase || self.detail != detail;
        self.phase = phase;
        self.detail = detail;
        if changed {
            self.started_at = Instant::now();
        }
        self.frame = (self.frame + 1) % Self::SPINNER_FRAMES.len();
    }

    /// Advance the spinner one frame without touching the phase timer.
    pub fn tick(&mut self) {
        self.frame = (self.frame + 1) % Self::SPINNER_FRAMES.len();
    }

    pub fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    pub fn format_elapsed(duration: Duration) -> String {
        let secs = duration.as_secs();
        if secs < 60 {
            format!("{:.1}s", duration.as_secs_f64())
        } else {
            format!("{}m {:02}s", secs / 60, secs % 60)
        }
    }

    pub fn format_status_line_at(&self, elapsed: Duration) -> String {
        match self.phase {
            AgentPhase::Idle => String::new(),
            _ => {
                let spinner = Self::SPINNER_FRAMES[self.frame];
                let label = match &self.detail {
                    Some(d) => format!("{}: {}", self.phase.as_str(), d),
                    None => self.phase.as_str().to_string(),
                };
                format!("{} {} ({})", spinner, label, Self::format_elapsed(elapsed))
            }
        }
    }

    pub fn format_status_line(&self) -> String {
        self.format_status_line_at(self.elapsed())
    }
}

impl Default for LiveActivityState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEventState, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn strip_ansi(s: &str) -> String {
        let mut result = String::new();
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                while let Some(&next) = chars.peek() {
                    chars.next();
                    if next == 'm' || next == 'H' || next == 'J' {
                        break;
                    }
                }
            } else {
                result.push(c);
            }
        }
        result
    }

    #[test]
    fn test_format_draw_sequence_avoids_full_clear_and_uses_sync_output() {
        let seq = format_draw_sequence("line1\nline2", 5, 10);
        assert!(!seq.contains("\x1b[2J"), "must not use full-screen clear");
        assert!(seq.starts_with("\x1b[?2026h\x1b[?25l\x1b[H"));
        assert!(seq.ends_with("\x1b[?25h\x1b[?2026l"));
        assert!(seq.contains("line1\x1b[K"));
        assert!(seq.contains("line2\x1b[K"));
        assert!(seq.contains("\x1b[J"));
        assert!(seq.contains("\x1b[6;11H"));
    }

    #[test]
    fn test_visible_window_follows_selection() {
        assert_eq!(visible_window(0, 30, 8), (0, 8));
        assert_eq!(visible_window(15, 30, 8), (8, 8)); // selection kept visible
        assert_eq!(visible_window(29, 30, 8), (22, 8)); // pinned to bottom
        assert_eq!(visible_window(0, 3, 8), (0, 3));
    }

    #[test]
    fn test_truncate_to_width_display_aware() {
        assert_eq!(truncate_to_width("hello", 10), "hello");
        let t = truncate_to_width("hello world", 8);
        assert_eq!(str_display_width(&t), 8); // "hello w…"
    }

    #[test]
    fn test_render_selection_panel_structure() {
        let rows: Vec<PickerRow> = (1..=12)
            .map(|i| PickerRow {
                label: format!("label-{}", i),
                description: format!("desc {}", i),
            })
            .collect();
        let panel = render_selection_panel("commands", &rows, 2, 60);
        assert!(panel.first().unwrap().starts_with("╭─"));
        assert!(panel.first().unwrap().contains("3/12")); // selected+1 / total
        assert!(panel.iter().any(|l| strip_ansi(l).contains("▸ label-3")));
        assert!(panel.iter().any(|l| l.contains("\x1b[90mdesc 3"))); // dimmed desc
        assert!(panel.iter().any(|l| l.contains("\x1b[7m"))); // active highlight
        assert!(panel
            .iter()
            .any(|l| l.contains("↑↓ navigate · Tab/Enter accept · Esc close")));
        assert!(panel.last().unwrap().contains("Esc close")); // footer last
        assert_eq!(panel.len(), 2 + 8 + 1); // borders + window + footer
        for line in &panel {
            assert!(str_display_width(&strip_ansi(line)) <= 60);
        }
    }

    #[test]
    fn test_render_selection_panel_narrow_terminal() {
        let rows = vec![PickerRow {
            label: "a-very-long-command-label".into(),
            description: "desc".into(),
        }];
        let panel = render_selection_panel("x", &rows, 0, 20);
        for line in &panel {
            assert!(
                str_display_width(&strip_ansi(line)) <= 20,
                "panel line overflows 20 cols: {:?}",
                strip_ansi(line)
            );
        }
        let row = strip_ansi(&panel[1]);
        assert!(row.contains("▸ a-very"), "active row missing: {:?}", row);
        assert!(row.contains('…'), "label must truncate: {:?}", row);

        // Extreme narrow: still no overflow, still renders.
        let tiny = render_selection_panel("x", &rows, 0, 10);
        for line in &tiny {
            assert!(
                str_display_width(&strip_ansi(line)) <= 10,
                "panel line overflows 10 cols: {:?}",
                strip_ansi(line)
            );
        }
        assert!(tiny.iter().any(|l| strip_ansi(l).contains("▸")));
    }

    #[test]
    fn test_selection_panel_counter_only_border_width() {
        // M1 regression: counter-only top border must match bottom border width.
        // Force the counter-only branch by using a narrow width where the title
        // doesn't fit but the counter does.
        let rows = vec![PickerRow {
            label: "cmd".into(),
            description: "".into(),
        }];
        // Width 18: title "commands" (8) + 3 = 11, counter "1/1" (3) + 3 = 6,
        // 11 + 6 = 17 > 18 - 2 = 16 inner, so title branch fails.
        // Counter-only: 6 + 1 = 7 <= 16, so this branch is taken.
        let panel = render_selection_panel("commands", &rows, 0, 18);
        let top = strip_ansi(&panel[0]);
        let bottom = strip_ansi(&panel[panel.len() - 2]);
        assert_eq!(
            str_display_width(&top),
            str_display_width(&bottom),
            "top border width {} != bottom border width {}",
            str_display_width(&top),
            str_display_width(&bottom)
        );
    }

    #[test]
    fn test_selection_panel_empty_desc_rows_align() {
        // M2 regression: rows with empty descriptions must have the same
        // display width as rows with descriptions, and the right rail must
        // be at the same column index.
        let rows = vec![
            PickerRow {
                label: "cmd1".into(),
                description: "has a description".into(),
            },
            PickerRow {
                label: "cmd2".into(),
                description: "".into(),
            },
            PickerRow {
                label: "cmd3".into(),
                description: "another desc".into(),
            },
        ];
        let panel = render_selection_panel("commands", &rows, 0, 60);
        // Find the content rows (skip top border, footer, and bottom border).
        let content_rows: Vec<&String> = panel.iter().filter(|l| l.starts_with("│ ")).collect();
        assert_eq!(content_rows.len(), 3);
        // All content rows must have the same display width.
        let widths: Vec<usize> = content_rows
            .iter()
            .map(|l| str_display_width(&strip_ansi(l)))
            .collect();
        assert!(
            widths.iter().all(|&w| w == widths[0]),
            "content row widths differ: {:?}",
            widths
        );
        // The right rail (│) must be at the same column index in all rows.
        let rail_positions: Vec<usize> = content_rows
            .iter()
            .map(|l| {
                // Char index, not byte offset: the active row's `▸` marker
                // is multi-byte, which would shift a byte-based rfind by
                // its extra bytes even though the display column is
                // identical.
                let chars: Vec<char> = strip_ansi(l).chars().collect();
                chars.iter().rposition(|&c| c == '│').unwrap()
            })
            .collect();
        assert!(
            rail_positions.iter().all(|&p| p == rail_positions[0]),
            "right rail positions differ: {:?}",
            rail_positions
        );
    }

    #[test]
    fn test_render_banner_adapts_to_widths() {
        for width in [24, 40, 80, 120] {
            let size = TerminalSize {
                cols: width,
                rows: 24,
            };
            let banner = render_banner("Test Title", width);
            let lines: Vec<&str> = banner.lines().collect();
            let expected_height = banner_height(size);
            assert_eq!(
                lines.len(),
                expected_height,
                "banner should have {} lines at width {}",
                expected_height,
                width
            );

            let clean_lines: Vec<String> = lines.iter().map(|l| strip_ansi(l)).collect();
            let widths: Vec<usize> = clean_lines.iter().map(|l| l.chars().count()).collect();
            assert!(
                widths.iter().all(|&w| w == widths[0]),
                "banner lines should have equal width at width {}: {:?}",
                width,
                widths
            );
            assert!(
                widths[0] <= width.into(),
                "banner width {} should not exceed terminal width {}",
                widths[0],
                width
            );
        }
    }

    #[test]
    fn test_wrap_text_handles_words_long_tokens_and_utf8() {
        let wrapped = wrap_text("hello world foo bar", 10);
        assert_eq!(wrapped, vec!["hello", "world foo", "bar"]);

        let long = wrap_text("abcdefghijklmnopqrstuvwxyz", 5);
        assert_eq!(long, vec!["abcde", "fghij", "klmno", "pqrst", "uvwxy", "z"]);

        let emoji = wrap_text("🚀🌍🔥", 2);
        assert_eq!(emoji, vec!["🚀🌍", "🔥"]);

        let cjk = wrap_text("你好世界", 2);
        assert_eq!(cjk, vec!["你好", "世界"]);

        let empty = wrap_text("line1\n\nline2", 10);
        assert_eq!(empty, vec!["line1", "", "line2"]);
    }

    #[test]
    fn test_format_diff_preview_for_width() {
        let diff = "  - old long line that should wrap\n  + new short line";

        let narrow = format_diff_preview_for_width(diff, 20);
        let narrow_lines: Vec<&str> = narrow.lines().collect();
        for line in &narrow_lines {
            assert!(
                line.chars().count() <= 20,
                "line too long: '{}' ({} chars)",
                line,
                line.chars().count()
            );
        }

        let wide = format_diff_preview_for_width(diff, 80);
        assert!(wide.contains("old long line that should wrap"));
    }

    #[test]
    fn test_viewport_resize_recalculates_layout_and_cursor() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("Hello world");
        vp.input_buffer = "some input".to_string();
        vp.cursor_chars = 4;

        let frame1 = vp.render_frame();
        assert!(frame1.contains("Test"));

        vp.on_resize(30, 12);
        let frame2 = vp.render_frame();
        assert!(frame2.contains("Test"));

        let (row, col) = vp.cursor_row_col();
        assert!(row < 12);
        assert!(col < 30);

        vp.on_resize(100, 30);
        let frame3 = vp.render_frame();
        assert!(frame3.contains("Test"));
    }

    #[test]
    fn test_popup_navigation_tab_and_esc() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.push_history("previous".to_string());
        vp.set_popup_items(vec!["/help".into(), "/tokens".into(), "/quit".into()]);

        // Up wraps to last item
        vp.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(vp.popup_selected, Some(2));

        // Down wraps to first item
        vp.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(vp.popup_selected, Some(0));

        // History not touched
        assert_eq!(vp.editor.history(), vec!["previous"]);

        // Render highlights selected
        let frame = vp.render_frame();
        assert!(frame.contains("▸ /help"));

        // Tab fills input and clears popup
        vp.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "/help");
        assert!(vp.popup_items.is_empty());

        // Esc clears popup
        vp.set_popup_items(vec!["/a".into(), "/b".into()]);
        vp.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(vp.popup_items.is_empty());
    }

    #[test]
    fn test_prompt_is_yellow_chevron() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        assert_eq!(vp.prompt_label, "> ");

        let frame = vp.render_frame();
        assert!(
            !frame.contains("hypercode> "),
            "the prompt marker must be just `>`, not the app name"
        );
        assert!(
            frame.contains("\x1b[1;33m> \x1b[0m"),
            "the `>` marker must be yellow: {:?}",
            frame
        );

        // Typed input renders after the colored marker, uncolored.
        vp.input_buffer = "hello".to_string();
        let frame2 = vp.render_frame();
        assert!(
            frame2.lines().any(|l| l == "\x1b[1;33m> \x1b[0mhello"),
            "expected colored marker followed by plain input, got:\n{}",
            frame2
        );
    }

    #[test]
    fn test_banner_uses_logo_theme() {
        // Default theme follows the HyperCode logo: purple + yellow.
        // The animated banner uses 256-color RGB codes.
        let banner = render_banner("HyperCode", 80);
        assert!(
            banner.contains("\x1b[38;2;107;54;176m"),
            "banner must use purple border (logo theme)"
        );
        // Yellow (248;208;44) appears in various combinations (fg, bg, with reset)
        assert!(
            banner.contains("248;208;44"),
            "banner must use yellow accents (logo theme)"
        );
    }

    #[test]
    fn test_separators_distinguish_zones() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("history line");

        let frame = vp.render_frame();
        let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
        let seps: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.is_empty() && l.chars().all(|c| c == '─'))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            seps.len(),
            2,
            "expected 2 zone separators (history|input, input|status), found at {:?}",
            seps
        );

        let transcript_idx = lines
            .iter()
            .position(|l| l.contains("history line"))
            .expect("transcript");
        let prompt_idx = lines
            .iter()
            .position(|l| l.starts_with("> "))
            .expect("prompt");
        let status_idx = lines
            .iter()
            .position(|l| l.contains("[BUILD]"))
            .expect("status");

        assert!(
            seps[0] > transcript_idx && seps[0] < prompt_idx,
            "first separator must sit between history and input (sep @ {}, history @ {}, prompt @ {})",
            seps[0],
            transcript_idx,
            prompt_idx
        );
        assert!(
            seps[1] > prompt_idx && seps[1] < status_idx,
            "second separator must sit between input and status (sep @ {}, prompt @ {}, status @ {})",
            seps[1],
            prompt_idx,
            status_idx
        );

        // Separators are full-width dim rules.
        let raw_lines: Vec<&str> = frame.lines().collect();
        for &i in &seps {
            assert!(
                raw_lines[i].starts_with("\x1b[90m") && raw_lines[i].contains("\x1b[0m"),
                "separator must be dimmed: {:?}",
                raw_lines[i]
            );
            assert_eq!(str_display_width(&lines[i]), 80);
        }

        // The transcript budget accounts for the two separator rows, and
        // the cursor stays anchored on the input line (which now sits one
        // row below the first separator).
        let (crow, _ccol) = vp.terminal_cursor_position();
        assert_eq!(crow as usize, prompt_idx);
    }

    #[test]
    fn test_status_renders_below_prompt() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("some transcript line");
        vp.set_update_notice("update available: v9.9.9".to_string());

        let frame = vp.render_frame();
        let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
        let prompt_idx = lines
            .iter()
            .position(|l| l.starts_with("> "))
            .expect("prompt rendered");
        let status_idx = lines
            .iter()
            .position(|l| l.contains("[BUILD]"))
            .expect("status rendered");
        assert!(
            status_idx > prompt_idx,
            "status must render below the prompt input line (status @ {}, prompt @ {})",
            status_idx,
            prompt_idx
        );

        // Cursor stays anchored in the input line, which now sits directly
        // above the status strip.
        let (crow, _ccol) = vp.terminal_cursor_position();
        assert_eq!(crow as usize, prompt_idx);
    }

    #[test]
    fn test_panel_renders_below_prompt() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("some transcript line");
        vp.set_popup_items(vec!["/help".into(), "/tokens".into()]);

        let frame = vp.render_frame();
        let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
        let prompt_idx = lines
            .iter()
            .position(|l| l.starts_with("> "))
            .expect("prompt line rendered");
        // The banner also uses `╭─`; the panel border is the one carrying
        // the scroll counter.
        let border_idx = lines
            .iter()
            .position(|l| l.starts_with("╭─") && l.contains("1/2"))
            .expect("panel top border rendered");
        assert!(
            border_idx > prompt_idx,
            "panel must render below the prompt (panel @ {}, prompt @ {})",
            border_idx,
            prompt_idx
        );
        assert!(lines[border_idx].contains("1/2")); // scroll counter
        assert!(lines.iter().any(|l| l.contains("▸ /help")));
        assert!(lines.last().unwrap().contains("Esc close")); // footer last
    }

    #[test]
    fn test_cursor_anchored_above_panel() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("line one");
        vp.set_popup_items(vec!["/help".into(), "/tokens".into()]);

        // Cursor must sit on the prompt line, which is ABOVE the panel.
        let (crow, _ccol) = vp.terminal_cursor_position();
        let frame = vp.render_frame();
        let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
        let border_idx = lines
            .iter()
            .position(|l| l.starts_with("╭─") && l.contains("1/2"))
            .expect("panel rendered");
        let prompt_idx = lines
            .iter()
            .position(|l| l.starts_with("> "))
            .expect("prompt rendered");
        assert!(
            (crow as usize) < border_idx,
            "cursor row {} must be above panel border {}",
            crow,
            border_idx
        );
        assert_eq!(crow as usize, prompt_idx);

        // With the panel closed the cursor position is unchanged.
        vp.clear_popup();
        let (crow2, _) = vp.terminal_cursor_position();
        assert_eq!(crow2 as usize, prompt_idx);
    }

    #[test]
    fn test_transcript_budget_accounts_for_panel() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        for i in 0..100 {
            vp.push_transcript(format!("t{}", i));
        }
        vp.enter_command_palette("");

        let used = 2 // zone separators (history|input, input|status); banner scrolls with content
            + vp.available_transcript_rows()
            + vp.status_lines().len()
            + vp.prompt_lines().len()
            + vp.panel_height();
        assert!(used <= 24, "layout exceeds terminal rows: {}", used);
        assert!(
            vp.render_frame().lines().count() <= 24,
            "rendered frame exceeds terminal rows: {}",
            vp.render_frame().lines().count()
        );

        // Panel height stays bounded regardless of match count.
        assert!(
            vp.command_palette_matches.len() > PICKER_MAX_VISIBLE,
            "test needs more matches than the window"
        );
        assert!(vp.panel_height() <= 2 + PICKER_MAX_VISIBLE + 1);
    }

    #[test]
    fn test_palette_capped_to_window() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 40 });
        vp.enter_command_palette("");

        let frame = vp.render_frame();
        let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
        let counter = format!("1/{}", vp.command_palette_matches.len());
        let top = lines
            .iter()
            .position(|l| l.starts_with("╭─") && l.contains(&counter))
            .expect("panel top");
        let bottom = lines
            .iter()
            .rposition(|l| l.starts_with("╰"))
            .expect("panel bottom");
        assert_eq!(lines[top + 1..bottom].len(), PICKER_MAX_VISIBLE);
        assert!(lines[top].contains(&counter));
    }

    #[test]
    fn test_shift_enter_and_bracketed_paste_keep_single_multiline_input() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Type "hello"
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "hello");

        // Shift+Enter inserts newline, does not submit
        let shift_enter = KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::SHIFT,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let action = vp.handle_key_event(shift_enter);
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(vp.input_buffer, "hello\n");

        // Type "world" on second line
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "hello\nworld");

        // prompt_lines() should have 2 lines
        let lines = vp.prompt_lines();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("hello"));
        assert!(lines[1].contains("world"));

        // Cursor should be on row 1 (second line) after "world"
        let (row, col) = vp.cursor_row_col();
        assert_eq!(row, 1);
        assert_eq!(col, 7); // indent (2) + "world" (5)

        // Bracketed paste with mixed line endings normalizes to \n
        vp.input_buffer = String::new();
        vp.cursor_chars = 0;
        vp.handle_paste("a\r\nb\rc");
        assert_eq!(vp.input_buffer, "a\nb\nc");

        // prompt_lines() should have 3 lines
        let lines = vp.prompt_lines();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("a"));
        assert!(lines[1].contains("b"));
        assert!(lines[2].contains("c"));

        // Plain Enter submits the entire multi-line text as one prompt
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match action {
            EditorAction::Submit(text) => {
                assert_eq!(text, "a\nb\nc");
            }
            other => panic!("expected Submit, got {:?}", other),
        }
    }

    #[test]
    fn test_transcript_scrolling_bounds_and_render() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 40, rows: 12 });
        for i in 0..25 {
            vp.push_transcript(format!("line {}", i));
        }

        // PageUp scrolls up
        vp.handle_key_event(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert!(vp.scroll_offset > 0);

        // PageDown scrolls down
        vp.handle_key_event(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert!(vp.scroll_offset == 0);

        // Shift+Up scrolls up one
        vp.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        assert_eq!(vp.scroll_offset, 1);

        // Shift+Down scrolls down one
        vp.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT));
        assert_eq!(vp.scroll_offset, 0);

        // Scroll offset clamps to max
        vp.scroll_up(9999);
        assert_eq!(vp.scroll_offset, vp.max_scroll_offset());

        // Render shows earlier lines when scrolled up
        vp.scroll_offset = 10;
        let frame = vp.render_frame();
        assert!(frame.contains("line 10"));

        // Appends preserve absolute position while scrolled up (spec §9):
        // the offset grows by the one line added below the viewport.
        vp.scroll_offset = 5;
        vp.push_transcript("new line");
        assert_eq!(vp.scroll_offset, 6);

        // on_resize clamps scroll_offset
        vp.scroll_offset = 100;
        vp.on_resize(40, 12);
        assert!(vp.scroll_offset <= vp.max_scroll_offset());
    }

    #[test]
    fn test_terminal_cursor_position_midline_utf8_and_wrapped() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.input_buffer = "héllo 🚀 世界".to_string();
        vp.cursor_chars = 3;

        let (row, col) = vp.cursor_row_col();
        // prompt_label is "> " = 2 columns, cursor at 3 into input
        assert_eq!(col, 5);
        assert_eq!(row, 0);

        let (_trow, tcol) = vp.terminal_cursor_position();
        assert_eq!(tcol, 5);

        // Wrapped prompt wider than cols
        vp.size = TerminalSize { cols: 20, rows: 12 };
        vp.input_buffer = "long input that wraps".to_string();
        vp.cursor_chars = 25;
        let (wrow, wcol) = vp.cursor_row_col();
        assert!(wrow > 0);
        assert!(wcol < 20);
    }

    #[test]
    fn test_viewport_handle_key_event_end_to_end() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Type "hlo", move left twice, type 'e', submit
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(action, EditorAction::Submit(s) if s == "helo"));

        // History recall
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "draft");

        vp.handle_key_event(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "helo");

        vp.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "draft");

        // Ctrl+C clears input buffer and popup
        vp.set_popup_items(vec!["/test".into()]);
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(vp.input_buffer.is_empty());
        assert!(vp.popup_items.is_empty());
        assert_eq!(vp.popup_selected, None);

        // Ctrl+D on empty buffer returns Eof
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(matches!(action, EditorAction::Eof));
    }

    fn loop_test_viewport() -> TuiViewport {
        TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 })
    }

    #[test]
    fn test_set_turn_running_syncs_busy_activity() {
        let mut vp = loop_test_viewport();
        vp.set_turn_running(true);
        assert!(vp.busy);
        assert!(vp.busy_activity.is_some(), "busy_activity must track busy");
        vp.set_turn_running(false);
        assert!(!vp.busy);
        assert!(vp.busy_activity.is_none(), "idle clears busy_activity");
    }

    #[test]
    fn test_ui_loop_idle_steer_becomes_prompt() {
        let mut vp = loop_test_viewport();
        let mut state = UiLoopState::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        let exit = state.handle_action(&mut vp, EditorAction::Steer("focus".into()), &tx);
        assert!(!exit);
        assert!(matches!(rx.try_recv(), Ok(UiCmd::Prompt(s)) if s == "focus"));
        assert!(vp.busy && vp.busy_activity.is_some());
        let entry = vp.transcript.last().expect("user entry pushed");
        assert!(matches!(entry.kind, TranscriptKind::User));
        assert!(entry.queued, "idle steer-as-prompt starts queued");
        assert_eq!(entry.source, "focus");
    }

    #[test]
    fn test_ui_loop_busy_steer_sends_steer() {
        let mut vp = loop_test_viewport();
        vp.set_turn_running(true);
        let mut state = UiLoopState::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::Steer("more tests".into()), &tx);
        assert!(matches!(rx.try_recv(), Ok(UiCmd::Steer(s)) if s == "more tests"));
        let entry = vp.transcript.last().expect("steer entry pushed");
        assert!(matches!(entry.kind, TranscriptKind::Steer));
        assert_eq!(entry.source, "more tests");
    }

    #[test]
    fn test_ui_loop_submit_queues_when_busy() {
        let mut vp = loop_test_viewport();
        vp.set_turn_running(true);
        let mut state = UiLoopState::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::Submit("second".into()), &tx);
        assert!(matches!(rx.try_recv(), Ok(UiCmd::Prompt(s)) if s == "second"));
        assert_eq!(state.queued_count(), 1);
        let entry = vp.transcript.last().expect("queued user entry");
        assert!(matches!(entry.kind, TranscriptKind::User) && entry.queued);
    }

    #[test]
    fn test_busy_status_shows_queued_count_and_steer_hint() {
        let mut vp = TuiViewport::new(
            "Test",
            TerminalSize {
                cols: 120,
                rows: 24,
            },
        );
        vp.kitty_keyboard = true;
        vp.set_turn_running(true);
        let mut state = UiLoopState::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::Submit("second".into()), &tx);
        state.handle_action(&mut vp, EditorAction::Submit("third".into()), &tx);
        assert_eq!(state.queued_count(), 2);

        let status = vp.status_lines().join("\n");
        assert!(
            status.contains("queued: 2"),
            "busy status must show queued count: {status:?}"
        );
        assert!(
            status.contains("Enter queue · Ctrl+Enter steer"),
            "busy status must show steer hint: {status:?}"
        );

        // One queued prompt starts: count drops but busy hints remain.
        state.apply_update(&mut vp, UiUpdate::TurnFinished { should_exit: false });
        let status = vp.status_lines().join("\n");
        assert!(
            status.contains("queued: 1"),
            "queued count must track the drain: {status:?}"
        );
        assert!(status.contains("Enter queue · Ctrl+Enter steer"));

        // Queue drained but a turn still runs: hints stay, count segment goes.
        state.apply_update(&mut vp, UiUpdate::TurnFinished { should_exit: false });
        assert!(vp.busy);
        let status = vp.status_lines().join("\n");
        assert!(
            !status.contains("queued:"),
            "no queued segment at zero: {status:?}"
        );
        assert!(status.contains("Enter queue · Ctrl+Enter steer"));

        // Idle: hints gone.
        state.apply_update(&mut vp, UiUpdate::TurnFinished { should_exit: false });
        assert!(!vp.busy);
        let status = vp.status_lines().join("\n");
        assert!(
            !status.contains("Enter queue"),
            "steer hint only while busy: {status:?}"
        );
    }

    #[test]
    fn test_busy_status_hint_without_kitty_uses_alt_enter() {
        // Terminals without kitty enhancement (e.g. xterm.js embeds) cannot
        // distinguish Ctrl+Enter from Enter — advertise Alt+Enter instead.
        let mut vp = TuiViewport::new(
            "Test",
            TerminalSize {
                cols: 120,
                rows: 24,
            },
        );
        assert!(!vp.kitty_keyboard);
        vp.set_turn_running(true);
        let status = vp.status_lines().join("\n");
        assert!(
            status.contains("Enter queue · Alt+Enter steer"),
            "non-kitty hint must advertise Alt+Enter: {status:?}"
        );
        assert!(
            !status.contains("Ctrl+Enter"),
            "non-kitty hint must not advertise Ctrl+Enter: {status:?}"
        );
    }

    #[test]
    fn test_busy_scrolled_status_shows_new_indicator_with_hints() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 12 });
        vp.kitty_keyboard = true;
        for i in 0..30 {
            vp.push_transcript(format!("line {}", i));
        }
        vp.set_turn_running(true);
        let mut state = UiLoopState::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::Submit("second".into()), &tx);
        state.handle_action(&mut vp, EditorAction::Submit("third".into()), &tx);
        vp.scroll_up(5);

        let status = vp.status_lines().join("\n");
        assert!(
            vp.render_frame().contains(" ▼ "),
            "scrolled busy frame must show scroll-to-bottom button"
        );
        assert!(
            status.contains("queued: 2"),
            "scrolled busy status must show queued count: {status:?}"
        );
        assert!(
            status.contains("Enter queue · Ctrl+Enter steer"),
            "scrolled busy status must show steer hint: {status:?}"
        );
    }

    #[test]
    fn test_mouse_wheel_scrolls_transcript() {
        // Regression: full-frame redraws leave terminal scrollback empty, so
        // mouse-wheel history scrolling must be handled by the app itself.
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 12 });
        for i in 0..40 {
            vp.push_transcript(format!("line {}", i));
        }
        let up = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(vp.handle_mouse_event(up), "wheel up should request redraw");
        assert_eq!(vp.scroll_offset, 3);
        let down = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            column: 5,
            row: 5,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert!(
            vp.handle_mouse_event(down),
            "wheel down should request redraw"
        );
        assert_eq!(vp.scroll_offset, 0);
    }

    fn mouse_at(
        kind: crossterm::event::MouseEventKind,
        col: u16,
        row: u16,
    ) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind,
            column: col,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        }
    }

    #[test]
    fn test_mouse_drag_selects_and_copies_text() {
        use crossterm::event::MouseButton;
        use crossterm::event::MouseEventKind;
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_entry(TranscriptKind::System, "hello world");
        vp.push_entry(TranscriptKind::System, "second line here");
        // Transcript starts right below the banner; col 2 = first content col.
        let r0 = vp.banner_height() as u16;
        assert!(vp.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 2, r0)));
        assert!(vp.handle_mouse_event(mouse_at(
            MouseEventKind::Drag(MouseButton::Left),
            8,
            r0 + 1
        )));
        assert!(vp.handle_mouse_event(mouse_at(MouseEventKind::Up(MouseButton::Left), 8, r0 + 1)));
        assert_eq!(
            vp.take_pending_copy().as_deref(),
            Some("hello world\nsecond"),
            "drag from (line0,col0) to (line1,col6) copies both lines sliced"
        );
        assert!(
            vp.selection.is_some(),
            "selection stays highlighted after copy"
        );
    }

    #[test]
    fn test_mouse_click_without_drag_produces_no_copy() {
        use crossterm::event::MouseButton;
        use crossterm::event::MouseEventKind;
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_entry(TranscriptKind::System, "hello world");
        let r0 = vp.banner_height() as u16;
        vp.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 3, r0));
        vp.handle_mouse_event(mouse_at(MouseEventKind::Up(MouseButton::Left), 3, r0));
        assert_eq!(vp.take_pending_copy(), None);
    }

    #[test]
    fn test_selection_highlight_renders_in_frame() {
        use crossterm::event::MouseButton;
        use crossterm::event::MouseEventKind;
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_entry(TranscriptKind::System, "hello world");
        let r0 = vp.banner_height() as u16;
        vp.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 3, r0));
        vp.handle_mouse_event(mouse_at(MouseEventKind::Drag(MouseButton::Left), 6, r0));
        let frame = vp.render_frame();
        assert!(
            frame.contains("\x1b[7m"),
            "selected segment must be reversed: {frame:?}"
        );
        // Any keypress clears the selection.
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(vp.selection.is_none());
    }

    #[test]
    fn test_osc52_sequence_format() {
        assert_eq!(osc52_sequence("hello"), "\x1b]52;c;aGVsbG8=\x07");
    }

    #[test]
    fn test_rebuild_transcript_from_history() {
        use hyperinfer_core::{ChatMessage, MessageRole, ToolCall};
        let msg = |role: MessageRole, content: &str| ChatMessage {
            role,
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            content_parts: None,
        };
        let history = vec![
            msg(MessageRole::System, "system prompt"),
            msg(MessageRole::User, "hi"),
            msg(MessageRole::Assistant, "# Title"),
            ChatMessage {
                role: MessageRole::Assistant,
                content: "Let me read that file.".to_string(),
                tool_calls: Some(vec![ToolCall {
                    id: "1".to_string(),
                    name: "read_file".to_string(),
                    arguments: "{}".to_string(),
                }]),
                tool_call_id: None,
                name: None,
                content_parts: None,
            },
            ChatMessage {
                role: MessageRole::Tool,
                content: "file body".to_string(),
                tool_calls: None,
                tool_call_id: Some("1".to_string()),
                name: Some("read_file".to_string()),
                content_parts: None,
            },
            msg(MessageRole::User, "again"),
        ];
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.rebuild_transcript_from_history(&history);
        assert_eq!(
            vp.transcript.len(),
            6,
            "system prompt skipped, prose+toolcall both shown"
        );
        assert!(
            vp.transcript.iter().all(|e| !e.queued),
            "resumed entries never render queued"
        );
        let kinds: Vec<&str> = vp
            .transcript
            .iter()
            .map(|e| match e.kind {
                TranscriptKind::User => "user",
                TranscriptKind::Assistant => "assistant",
                TranscriptKind::ToolCall => "toolcall",
                TranscriptKind::ToolResult => "toolresult",
                _ => "other",
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "assistant",
                "assistant",
                "toolcall",
                "toolresult",
                "user"
            ],
            "{kinds:?}"
        );
        let frame = vp.render_frame();
        assert!(
            frame.contains("Title"),
            "assistant markdown rendered: no raw #"
        );
        assert!(frame.contains("⚙"), "tool-call marker present");
        assert!(frame.contains("✓"), "tool-result marker present");
        let hist: Vec<&String> = vp.editor.history().iter().collect();
        assert!(
            hist.iter().any(|h| h.as_str() == "hi") && hist.iter().any(|h| h.as_str() == "again"),
            "user messages repopulate editor recall: {hist:?}"
        );
    }

    #[test]
    fn test_rebuild_at_narrow_width_no_panic() {
        use hyperinfer_core::{ChatMessage, MessageRole};
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 40, rows: 12 });
        let history: Vec<ChatMessage> = (0..50)
            .map(|i| ChatMessage {
                role: if i % 2 == 0 {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                },
                content: format!("message {} with some longer content to wrap", i),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                content_parts: None,
            })
            .collect();
        vp.rebuild_transcript_from_history(&history);
        let _ = vp.render_frame();
    }
    #[test]
    fn test_ui_loop_turn_finished_drains_queue_then_idles() {
        let mut vp = loop_test_viewport();
        let mut state = UiLoopState::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::Submit("one".into()), &tx);
        state.handle_action(&mut vp, EditorAction::Submit("two".into()), &tx);
        assert_eq!(state.queued_count(), 1);
        let exit = state.apply_update(&mut vp, UiUpdate::TurnFinished { should_exit: false });
        assert!(!exit);
        assert!(vp.busy, "queued prompt auto-starts: still busy");
        assert_eq!(state.queued_count(), 0);
        state.apply_update(&mut vp, UiUpdate::TurnFinished { should_exit: false });
        assert!(
            !vp.busy && vp.busy_activity.is_none(),
            "queue drained => idle, both cleared"
        );
    }

    #[test]
    fn test_ui_loop_prompt_started_marks_user_started() {
        let mut vp = loop_test_viewport();
        let mut state = UiLoopState::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::Submit("hi".into()), &tx);
        assert!(vp.transcript[0].queued);
        state.apply_update(&mut vp, UiUpdate::PromptStarted("hi".to_string()));
        assert!(!vp.transcript[0].queued, "started prompt flips queued flag");
    }

    #[test]
    fn test_ui_loop_cancel_clears_pending_and_resets_panels() {
        let mut vp = loop_test_viewport();
        vp.set_turn_running(true);
        vp.editor.set_buffer("draft text");
        vp.sync_from_editor();
        vp.set_pending_approval(Some(PendingApproval {
            preview: "bash ls".to_string(),
            reason: "needs approval".to_string(),
        }));
        vp.set_popup_items(vec!["item".to_string()]);
        vp.enter_command_palette("");
        let mut state = UiLoopState::new();
        let (rtx, mut rrx) = tokio::sync::oneshot::channel::<bool>();
        state.pending_responder = Some(rtx);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();

        state.handle_action(&mut vp, EditorAction::CancelTurn, &tx);

        assert!(matches!(rx.try_recv(), Ok(UiCmd::CancelTurn)));
        assert!(
            vp.pending_approval.is_none(),
            "pending approval cleared on cancel"
        );
        assert!(
            state.pending_responder.is_none(),
            "responder dropped (deny)"
        );
        assert!(
            rrx.try_recv().is_err(),
            "dropped responder resolves Err/deny"
        );
        assert!(!vp.command_palette_mode, "palette reset after busy Ctrl-C");
        assert!(vp.popup_items.is_empty(), "popup reset after busy Ctrl-C");
        assert_eq!(
            vp.editor.buffer(),
            "draft text",
            "draft preserved on cancel"
        );
    }

    #[test]
    fn test_ui_loop_approval_answer_responds() {
        let mut vp = loop_test_viewport();
        vp.set_pending_approval(Some(PendingApproval {
            preview: "bash ls".to_string(),
            reason: "needs approval".to_string(),
        }));
        let mut state = UiLoopState::new();
        let (rtx, mut rrx) = tokio::sync::oneshot::channel::<bool>();
        state.pending_responder = Some(rtx);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
        state.handle_action(&mut vp, EditorAction::ApprovalAnswer(true), &tx);
        assert!(vp.pending_approval.is_none());
        assert!(matches!(rrx.try_recv(), Ok(true)));
    }

    #[test]
    fn test_ui_loop_approval_mode_echo_syncs_build_mode() {
        let mut vp = loop_test_viewport();
        let mut state = UiLoopState::new();

        state.apply_update(
            &mut vp,
            UiUpdate::ApprovalModeChanged(ApprovalMode::ApproveAll),
        );
        assert_eq!(vp.approval_mode, ApprovalMode::ApproveAll);
        assert_eq!(
            vp.build_approval_mode,
            ApprovalMode::ApproveAll,
            "build-mode echo updates the restore slot"
        );

        // Plan echo must not clobber the remembered build mode, so the
        // CycleMode restore (ChatOnly -> build_approval_mode) still works.
        state.apply_update(&mut vp, UiUpdate::ApprovalModeChanged(ApprovalMode::Plan));
        assert_eq!(vp.approval_mode, ApprovalMode::Plan);
        assert_eq!(vp.build_approval_mode, ApprovalMode::ApproveAll);
    }

    #[test]
    fn test_model_changed_updates_status_bar() {
        let mut vp = loop_test_viewport();
        vp.status_bar =
            "Model: qwen3.8-next-flash | Workspace: /tmp/repo | Sandbox: Host".to_string();
        let mut state = UiLoopState::new();
        state.apply_update(
            &mut vp,
            UiUpdate::ModelChanged("muse-glimmer-1.5-30b".to_string()),
        );
        assert_eq!(
            vp.status_bar,
            "Model: muse-glimmer-1.5-30b | Workspace: /tmp/repo | Sandbox: Host"
        );
    }

    #[test]
    fn test_ui_loop_apply_agent_events_builds_entries() {
        let mut vp = loop_test_viewport();
        let mut state = UiLoopState::new();
        state.apply_update(
            &mut vp,
            UiUpdate::Agent(AgentEvent::StepStarted { step: 1 }),
        );
        state.apply_update(
            &mut vp,
            UiUpdate::Agent(AgentEvent::AssistantDelta {
                text: "hel".to_string(),
            }),
        );
        state.apply_update(
            &mut vp,
            UiUpdate::Agent(AgentEvent::AssistantDelta {
                text: "lo".to_string(),
            }),
        );
        state.apply_update(
            &mut vp,
            UiUpdate::Agent(AgentEvent::AssistantResponse {
                content: "hello".to_string(),
                tool_calls: Vec::new(),
            }),
        );
        state.apply_update(
            &mut vp,
            UiUpdate::Agent(AgentEvent::ToolExecuted {
                tool_call: hyperinfer_core::ToolCall {
                    id: "1".to_string(),
                    name: "read_file".to_string(),
                    arguments: "{}".to_string(),
                },
                output: crate::tool::ToolOutput {
                    content: "file body".to_string(),
                    is_error: false,
                },
            }),
        );
        assert!(vp
            .transcript
            .iter()
            .any(|e| matches!(e.kind, TranscriptKind::Step) && e.source.contains("Step 1")));
        let assistant = vp
            .transcript
            .iter()
            .find(|e| matches!(e.kind, TranscriptKind::Assistant))
            .expect("assistant entry");
        assert_eq!(assistant.source, "hello");
        assert!(
            assistant.rendered.is_some(),
            "final response finalizes entry"
        );
        assert!(vp.transcript.iter().any(
            |e| matches!(e.kind, TranscriptKind::ToolResult) && e.source.contains("read_file")
        ));
    }

    #[test]
    fn test_ctrl_enter_steers_with_draft() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.set_buffer("focus tests");
        vp.sync_from_editor();

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::Steer(ref s) if s == "focus tests"),
            "expected Steer(\"focus tests\"), got {action:?}"
        );
        assert!(
            vp.editor.buffer().is_empty(),
            "editor buffer must be cleared"
        );
        assert!(vp.input_buffer.is_empty(), "input buffer must be cleared");
    }

    #[test]
    fn test_ctrl_j_steers() {
        // Legacy Ctrl+J: in raw mode crossterm 0.28 parses byte 0x0A as
        // Char('j')+CONTROL (parse.rs `b'\x01'..=b'\x1A'` arm).
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.set_buffer("steer via ctrl-j");
        vp.sync_from_editor();
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::Steer(ref s) if s == "steer via ctrl-j"),
            "expected Steer, got {action:?}"
        );
        assert!(vp.input_buffer.is_empty());

        // Kitty CSI-u form: codepoint 10 ('\n') with CONTROL modifier
        // (crossterm parses '\n' as Char('\n') when raw mode is on).
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.set_buffer("steer via lf");
        vp.sync_from_editor();
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::Steer(ref s) if s == "steer via lf"),
            "expected Steer, got {action:?}"
        );
        assert!(vp.input_buffer.is_empty());
    }

    #[test]
    fn test_alt_enter_steers_with_draft() {
        // Alt+Enter (ESC-prefixed) is distinguishable from plain Enter in
        // every legacy terminal — the no-kitty steer path.
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.set_buffer("steer via alt-enter");
        vp.sync_from_editor();
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(
            matches!(action, EditorAction::Steer(ref s) if s == "steer via alt-enter"),
            "expected Steer, got {action:?}"
        );
        assert!(vp.input_buffer.is_empty());
    }

    #[test]
    fn test_f2_steers_with_draft() {
        // F2 reaches the PTY untouched in virtually every terminal
        // (including web terminals that swallow Ctrl/Alt+Enter chords).
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.set_buffer("steer via f2");
        vp.sync_from_editor();
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
        assert!(
            matches!(action, EditorAction::Steer(ref s) if s == "steer via f2"),
            "expected Steer, got {action:?}"
        );
        assert!(vp.input_buffer.is_empty());
    }

    #[test]
    fn test_parse_ansi_items_tilde_terminated_csi() {
        // CSI final bytes are 0x40..=0x7E (e.g. '~' in ESC[200~ bracketed
        // paste), not just alphabetic.
        let items = parse_ansi_items("\x1b[200~hello");
        assert!(
            matches!(&items[0], AnsiItem::Ansi(seq) if seq == "\x1b[200~"),
            "{items:?}"
        );
        assert!(matches!(items[1], AnsiItem::Ch('h')), "{items:?}");
    }

    #[test]
    fn test_wrap_ansi_line_reopens_and_closes_sgr() {
        // A styled span split across wrapped lines must close at each line
        // end and reopen at the next line start, so styles neither leak
        // onto following chrome nor vanish at slice boundaries.
        let lines = wrap_ansi_line("\x1b[1mhello world this is bold", 10);
        assert!(lines.len() > 1, "{lines:?}");
        assert!(
            lines[0].ends_with("\x1b[0m"),
            "first line must close SGR: {lines:?}"
        );
        assert!(
            lines[1].starts_with("\x1b[1m"),
            "second line must reopen SGR: {lines:?}"
        );
    }

    #[test]
    fn test_mouse_capture_opt_out_env() {
        assert!(!mouse_capture_enabled_for(Some("1")));
        assert!(!mouse_capture_enabled_for(Some("true")));
        assert!(!mouse_capture_enabled_for(Some("TRUE")));
        assert!(mouse_capture_enabled_for(Some("0")));
        assert!(mouse_capture_enabled_for(Some("false")));
        assert!(mouse_capture_enabled_for(None));
    }

    #[test]
    fn test_ctrl_enter_idle_empty_is_noop() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        assert!(!vp.busy);
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::Continue),
            "empty-draft Ctrl+Enter must be a no-op, got {action:?}"
        );
    }

    #[test]
    fn test_pending_approval_keys() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.editor.set_buffer("keep me");
        vp.sync_from_editor();

        let pending = || {
            Some(PendingApproval {
                preview: "rm -rf /tmp/x".to_string(),
                reason: "destructive command".to_string(),
            })
        };

        // 'y' approves; draft untouched.
        vp.set_pending_approval(pending());
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(
            matches!(action, EditorAction::ApprovalAnswer(true)),
            "expected ApprovalAnswer(true), got {action:?}"
        );
        assert_eq!(vp.input_buffer, "keep me");
        assert_eq!(vp.editor.buffer(), "keep me");

        // Esc denies.
        vp.set_pending_approval(pending());
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            matches!(action, EditorAction::ApprovalAnswer(false)),
            "expected ApprovalAnswer(false), got {action:?}"
        );
        assert_eq!(vp.input_buffer, "keep me");

        // 'N' denies.
        vp.set_pending_approval(pending());
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        assert!(
            matches!(action, EditorAction::ApprovalAnswer(false)),
            "expected ApprovalAnswer(false) for N, got {action:?}"
        );

        // Other keys are swallowed: Continue, draft unchanged, still pending.
        vp.set_pending_approval(pending());
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(
            matches!(action, EditorAction::Continue),
            "expected Continue for unrelated key, got {action:?}"
        );
        assert_eq!(vp.input_buffer, "keep me");
        assert_eq!(vp.editor.buffer(), "keep me");
        assert!(vp.pending_approval.is_some());

        // Ctrl-C cancels the turn; the loop clears the pending approval.
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::CancelTurn),
            "expected CancelTurn, got {action:?}"
        );
    }

    #[test]
    fn test_busy_esc_cancels_turn_and_keeps_draft() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_busy(true);
        vp.editor.set_buffer("draft survives esc");
        vp.sync_from_editor();

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            matches!(action, EditorAction::CancelTurn),
            "expected CancelTurn, got {action:?}"
        );
        assert_eq!(vp.editor.buffer(), "draft survives esc");
    }

    #[test]
    fn test_idle_esc_does_not_cancel() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            !matches!(action, EditorAction::CancelTurn),
            "idle Esc must not cancel, got {action:?}"
        );
    }

    #[test]
    fn test_busy_ctrl_c_cancels_turn() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_busy(true);
        vp.editor.set_buffer("draft survives cancel");
        vp.sync_from_editor();

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::CancelTurn),
            "expected CancelTurn, got {action:?}"
        );
        // Spec §6: the current draft is preserved on cancel.
        assert_eq!(vp.input_buffer, "draft survives cancel");
        assert_eq!(vp.editor.buffer(), "draft survives cancel");
    }

    #[test]
    fn test_busy_ctrl_d_empty_shutdowns() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_busy(true);
        assert!(vp.input_buffer.is_empty());

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::Shutdown),
            "expected Shutdown, got {action:?}"
        );

        // Busy Ctrl-D with a non-empty draft keeps existing editor behavior
        // (forward delete), it must not shut down.
        vp.editor.set_buffer("abc");
        vp.sync_from_editor();
        vp.editor.set_cursor_chars(0);
        vp.sync_from_editor();
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(
            matches!(action, EditorAction::Redraw),
            "expected Redraw for busy Ctrl-D with draft, got {action:?}"
        );
        assert_eq!(vp.input_buffer, "bc");
    }

    #[test]
    fn test_direct_input_buffer_mutation_syncs_to_editor() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        // Directly mutate the public fields (simulating caller behavior)
        vp.input_buffer = "hello".to_string();
        vp.cursor_chars = 2;
        // Now handle a key event — should sync to editor first, not overwrite
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "heXllo");
        assert_eq!(vp.cursor_chars, 3);
    }

    #[test]
    fn test_char_display_width_and_wide_cursor_position() {
        // ASCII
        assert_eq!(char_display_width('A'), 1);
        assert_eq!(char_display_width(' '), 1);
        // Combining mark
        assert_eq!(char_display_width('\u{0301}'), 0);
        // CJK
        assert_eq!(char_display_width('世'), 2);
        assert_eq!(char_display_width('界'), 2);
        // Emoji
        assert_eq!(char_display_width('🚀'), 2);
        // Hangul
        assert_eq!(char_display_width('한'), 2);

        // Cursor position with wide characters
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.input_buffer = "héllo 🚀 世界".to_string();
        // cursor_chars = 9 means after "héllo 🚀 世" (9 codepoints)
        // Display width: "> " (2) + "héllo " (6) + "🚀" (2) + " " (1) + "世" (2) = 13
        vp.cursor_chars = 9;
        let (row, col) = vp.cursor_row_col();
        assert_eq!(row, 0);
        assert_eq!(col, 13);
    }

    #[test]
    fn test_command_palette_open_close() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Open palette
        vp.enter_command_palette("");
        assert!(vp.command_palette_mode);
        assert_eq!(vp.command_palette_prefix, "");

        // Close palette
        vp.exit_command_palette();
        assert!(!vp.command_palette_mode);
        assert_eq!(vp.command_palette_prefix, "");
    }

    #[test]
    fn test_command_palette_filtering() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Open and filter
        vp.enter_command_palette("");
        vp.update_command_palette("help");

        assert_eq!(vp.command_palette_prefix, "help");
        assert_eq!(vp.command_palette_matches.len(), 1);
        assert_eq!(vp.command_palette_matches[0].name, "help");
    }

    #[test]
    fn test_command_palette_navigation() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Open palette
        vp.enter_command_palette("");

        // Navigate down
        vp.command_palette_down();
        assert_eq!(vp.command_palette_selected, 1);

        // Navigate up
        vp.command_palette_up();
        assert_eq!(vp.command_palette_selected, 0);

        // Wrap around at bottom
        let max = vp.command_palette_matches.len() - 1;
        for _ in 0..max + 1 {
            vp.command_palette_down();
        }
        assert_eq!(vp.command_palette_selected, 0);

        // Wrap around at top
        vp.command_palette_up();
        assert_eq!(vp.command_palette_selected, max);
    }

    #[test]
    fn test_command_palette_selected_command() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Open and filter to a single command
        vp.enter_command_palette("");
        vp.update_command_palette("help");

        let selected = vp.command_palette_selected_command();
        assert!(selected.is_some());
        assert_eq!(selected.unwrap().name, "help");
    }

    #[test]
    fn test_command_palette_exit_clears_state() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Open, filter, then exit
        vp.enter_command_palette("");
        vp.update_command_palette("help");
        vp.exit_command_palette();

        assert!(!vp.command_palette_mode);
        assert_eq!(vp.command_palette_prefix, "");
        assert_eq!(vp.command_palette_selected, 0);
        assert!(vp.command_palette_matches.is_empty());
    }

    #[test]
    fn test_command_palette_prefix_update() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        vp.enter_command_palette("");
        vp.update_command_palette("h");
        assert_eq!(vp.command_palette_prefix, "h");

        vp.update_command_palette("he");
        assert_eq!(vp.command_palette_prefix, "he");

        vp.update_command_palette("hel");
        assert_eq!(vp.command_palette_prefix, "hel");
    }

    #[test]
    fn test_command_palette_tab_autocomplete() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.enter_command_palette("he");
        assert!(vp.command_palette_mode);
        assert!(vp.command_palette_matches.iter().any(|c| c.name == "help"));

        // Simulate Tab autocomplete
        if let Some(cmd) = vp.command_palette_selected_command() {
            let takes_args = cmd.usage.contains('[');
            vp.input_buffer = if takes_args {
                format!("/{} ", cmd.name)
            } else {
                format!("/{}", cmd.name)
            };
            vp.cursor_chars = vp.input_buffer.chars().count();
            vp.exit_command_palette();
        }

        assert!(!vp.command_palette_mode);
        assert_eq!(vp.input_buffer, "/help");
    }

    #[test]
    fn test_enter_accepts_completion_without_submitting() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.input_buffer = "/approval au".to_string();
        vp.cursor_chars = vp.input_buffer.chars().count();
        vp.refresh_completions();
        assert!(!vp.completion_candidates.is_empty());

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            !matches!(action, EditorAction::Submit(_)),
            "Enter must accept the completion, not submit"
        );
        assert!(matches!(action, EditorAction::Redraw));
        assert_eq!(vp.input_buffer, "/approval auto");
        assert!(
            vp.completion_candidates.is_empty(),
            "panel must close after accept"
        );
    }

    #[test]
    fn test_enter_accepts_popup_item() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_popup_items(vec!["choice-a".into(), "choice-b".into()]);

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!matches!(action, EditorAction::Submit(_)));
        assert_eq!(vp.input_buffer, "choice-a");
        assert!(vp.popup_items.is_empty());
    }

    #[test]
    fn test_palette_enter_still_submits_command() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.input_buffer = "/mod".to_string();
        vp.enter_command_palette("mod");

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match action {
            EditorAction::Submit(line) => {
                assert!(line.starts_with("/model"), "expected /model…, got {}", line)
            }
            other => panic!("palette Enter must submit, got {:?}", other),
        }
    }

    #[test]
    fn test_command_palette_space_exit() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.enter_command_palette("mo");
        assert!(vp.command_palette_mode);

        // Simulate space to exit palette and continue typing
        vp.exit_command_palette();
        vp.input_buffer.push(' ');
        vp.cursor_chars += 1;

        assert!(!vp.command_palette_mode);
        assert_eq!(vp.input_buffer, " ");
    }

    #[test]
    fn test_tui_slash_argument_completion_tab() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });

        // Type "/approval au"
        vp.input_buffer = "/approval au".to_string();
        vp.cursor_chars = vp.input_buffer.chars().count();

        // Trigger completion refresh
        vp.refresh_completions();

        // Should have "auto" as a candidate
        assert!(!vp.completion_candidates.is_empty());
        let has_auto = vp.completion_candidates.iter().any(|c| c.value == "auto");
        assert!(has_auto, "Expected 'auto' in completion candidates");

        // Select the "auto" candidate
        let auto_idx = vp
            .completion_candidates
            .iter()
            .position(|c| c.value == "auto")
            .unwrap();
        vp.completion_selected = auto_idx;

        // Apply completion
        let applied = vp.apply_selected_completion();
        assert!(applied);
        assert_eq!(vp.input_buffer, "/approval auto");
    }

    #[test]
    fn test_tui_skills_completion_tab() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_completion_skills(vec!["hypercode-setup".into(), "migrate-from-cursor".into()]);
        vp.input_buffer = "/skills migrate".to_string();
        vp.cursor_chars = vp.input_buffer.chars().count();
        vp.refresh_completions();
        assert!(!vp.completion_candidates.is_empty());

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(action, EditorAction::Redraw));
        assert_eq!(vp.input_buffer, "/skills migrate-from-cursor");
    }

    #[test]
    fn test_update_notice_status_line() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("hello");

        vp.set_update_notice("update available: v9.9.9 — run /update".to_string());
        let status = vp.status_lines();
        assert!(
            status[0].contains("↻ update available: v9.9.9"),
            "status line: {:?}",
            status[0]
        );
        assert!(status[0].contains("\x1b[90m"), "notice must be dimmed");

        // The frame renders the notice.
        let frame = vp.render_frame();
        assert!(frame.contains("update available: v9.9.9"));

        // On a narrow terminal the status block wraps and the transcript
        // budget shrinks accordingly (row math flows through status_lines).
        let mut narrow = TuiViewport::new("Test", TerminalSize { cols: 30, rows: 24 });
        narrow.push_transcript("hello");
        let before = narrow.available_transcript_rows();
        narrow.set_update_notice("update available: v9.9.9 — run /update".to_string());
        assert!(
            narrow.available_transcript_rows() < before,
            "wrapped notice must consume transcript rows"
        );
    }

    #[test]
    fn test_tui_at_path_completion_midline_tab() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("main.rs"), "fn main() {}").unwrap();

        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_completion_context(crate::completions::CompletionContext {
            workspace_root: Some(tmp.path().to_path_buf()),
            models: Vec::new(),
            mcp_servers: Vec::new(),
            skills: Vec::new(),
            max_results: 20,
        });

        // Type "check @src/ma"
        vp.input_buffer = "check @src/ma".to_string();
        vp.cursor_chars = vp.input_buffer.chars().count();

        // Trigger completion refresh
        vp.refresh_completions();

        // Should have "src/main.rs" as a candidate
        assert!(!vp.completion_candidates.is_empty());
        let values: Vec<String> = vp
            .completion_candidates
            .iter()
            .map(|c| c.value.clone())
            .collect();
        let has_main = values.iter().any(|v| v == "@src/main.rs");
        assert!(
            has_main,
            "Expected '@src/main.rs' in completion candidates, got: {:?}",
            values
        );

        // Select the "@src/main.rs" candidate
        let main_idx = vp
            .completion_candidates
            .iter()
            .position(|c| c.value == "@src/main.rs")
            .unwrap();
        vp.completion_selected = main_idx;

        // Apply completion
        let applied = vp.apply_selected_completion();
        assert!(applied);
        assert_eq!(vp.input_buffer, "check @src/main.rs");
    }

    #[test]
    fn test_live_activity_state_status_lines_and_elapsed() {
        use crate::agent::AgentPhase;
        use std::time::Duration;

        let mut state = LiveActivityState::new();

        // Idle produces empty status line
        state.set_phase(AgentPhase::Idle, None);
        assert_eq!(state.format_status_line_at(Duration::from_secs(0)), "");

        // WaitingForModel
        state.set_phase(AgentPhase::WaitingForModel, None);
        let line = state.format_status_line_at(Duration::from_secs_f64(1.5));
        assert!(line.contains("waiting_for_model"));
        assert!(line.contains("1.5s"));

        // Thinking with detail
        state.set_phase(AgentPhase::Thinking, Some("analyzing code".to_string()));
        let line = state.format_status_line_at(Duration::from_secs_f64(2.3));
        assert!(line.contains("thinking"));
        assert!(line.contains("analyzing code"));
        assert!(line.contains("2.3s"));

        // RunningTool with detail
        state.set_phase(AgentPhase::RunningTool, Some("grep".to_string()));
        let line = state.format_status_line_at(Duration::from_secs_f64(0.7));
        assert!(line.contains("running_tool"));
        assert!(line.contains("grep"));
        assert!(line.contains("0.7s"));

        // AwaitingApproval with detail
        state.set_phase(
            AgentPhase::AwaitingApproval,
            Some("rm -rf /tmp".to_string()),
        );
        let line = state.format_status_line_at(Duration::from_secs_f64(3.1));
        assert!(line.contains("awaiting_approval"));
        assert!(line.contains("rm -rf /tmp"));
        assert!(line.contains("3.1s"));

        // Spinner frames cycle
        let frame0 = state.frame;
        state.set_phase(AgentPhase::Thinking, Some("x".to_string()));
        assert_ne!(state.frame, frame0);

        // format_elapsed < 60s
        assert_eq!(
            LiveActivityState::format_elapsed(Duration::from_secs_f64(45.6)),
            "45.6s"
        );

        // format_elapsed >= 60s
        assert_eq!(
            LiveActivityState::format_elapsed(Duration::from_secs(125)),
            "2m 05s"
        );
    }

    #[test]
    fn test_shift_tab_cycles_mode() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.approval_mode = ApprovalMode::AutoApprove;

        // Shift+Tab cycles to next mode
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        assert!(matches!(action, EditorAction::CycleMode));
    }

    #[test]
    fn test_tab_on_empty_buffer_cycles_mode() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.approval_mode = ApprovalMode::AutoApprove;

        // Tab on empty buffer cycles mode
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(action, EditorAction::CycleMode));
    }

    #[test]
    fn test_tab_on_non_empty_buffer_does_not_cycle_mode() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.approval_mode = ApprovalMode::AutoApprove;

        // Type something first
        vp.handle_key_event(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        assert_eq!(vp.input_buffer, "h");

        // Tab on non-empty buffer should not cycle mode (triggers completion instead)
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(!matches!(action, EditorAction::CycleMode));
    }

    #[test]
    fn test_mode_cycling_sequence() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.approval_mode = ApprovalMode::AutoApprove;

        // Cycle through all modes
        for _ in 0..6 {
            vp.handle_key_event(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
            vp.approval_mode = vp.approval_mode.cycle();
        }

        // After 6 cycles, should be back to AutoApprove
        assert_eq!(vp.approval_mode, ApprovalMode::AutoApprove);
    }

    #[test]
    fn test_tui_viewport_defaults_to_smart_sandbox() {
        let vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        assert_eq!(vp.approval_mode, ApprovalMode::SmartSandbox);
        assert_eq!(vp.build_approval_mode, ApprovalMode::SmartSandbox);
    }

    #[test]
    fn test_approval_mode_cycle_restores_build_mode() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_approval_mode(ApprovalMode::ApproveMutations);
        assert_eq!(vp.approval_mode, ApprovalMode::ApproveMutations);
        assert_eq!(vp.build_approval_mode, ApprovalMode::ApproveMutations);

        // Cycle: Build -> Plan
        vp.approval_mode = ApprovalMode::Plan;
        assert_eq!(vp.approval_mode, ApprovalMode::Plan);

        // Cycle: Plan -> Chat
        vp.approval_mode = ApprovalMode::ChatOnly;
        assert_eq!(vp.approval_mode, ApprovalMode::ChatOnly);

        // Cycle: Chat -> Build (should restore ApproveMutations, not AutoApprove)
        vp.approval_mode = vp.build_approval_mode;
        assert_eq!(vp.approval_mode, ApprovalMode::ApproveMutations);
    }

    #[test]
    fn test_set_approval_mode_updates_build_mode() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_approval_mode(ApprovalMode::ApproveAll);
        assert_eq!(vp.approval_mode, ApprovalMode::ApproveAll);
        assert_eq!(vp.build_approval_mode, ApprovalMode::ApproveAll);

        // Setting to Plan should not update build_approval_mode
        vp.set_approval_mode(ApprovalMode::Plan);
        assert_eq!(vp.approval_mode, ApprovalMode::Plan);
        assert_eq!(vp.build_approval_mode, ApprovalMode::ApproveAll);

        // Setting back to a build mode should update build_approval_mode
        vp.set_approval_mode(ApprovalMode::SmartSandbox);
        assert_eq!(vp.approval_mode, ApprovalMode::SmartSandbox);
        assert_eq!(vp.build_approval_mode, ApprovalMode::SmartSandbox);
    }

    #[test]
    fn test_status_bar_shows_mode_badge() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.approval_mode = ApprovalMode::AutoApprove;
        vp.status_bar = "Model: test | Workspace: /tmp".to_string();

        let lines = vp.status_lines();
        assert!(!lines.is_empty());
        assert!(lines[0].contains("[BUILD]"));

        // Change to Plan mode
        vp.approval_mode = ApprovalMode::Plan;
        let lines = vp.status_lines();
        assert!(lines[0].contains("[PLAN]"));

        // Change to Chat mode
        vp.approval_mode = ApprovalMode::ChatOnly;
        let lines = vp.status_lines();
        assert!(lines[0].contains("[CHAT]"));
    }

    #[test]
    fn test_transcript_kinds_render_distinct_gutters() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_entry(TranscriptKind::User, "hello user");
        let assistant = vp.begin_assistant();
        vp.append_assistant_delta(assistant, "hello assistant");
        vp.finalize_assistant(assistant);
        vp.push_entry(TranscriptKind::ToolCall, "read_file src/main.rs");
        vp.push_entry(TranscriptKind::ToolResult, "tool result text");
        vp.push_entry(TranscriptKind::Step, "── Step 1 ──");
        vp.push_entry(TranscriptKind::System, "system note");
        vp.push_entry(TranscriptKind::Error, "something broke");
        vp.push_entry(TranscriptKind::Steer, "steer text");

        assert_eq!(vp.transcript.len(), 8);
        assert!(matches!(vp.transcript[0].kind, TranscriptKind::User));
        assert_eq!(vp.transcript[0].source, "hello user");
        assert!(!vp.transcript[0].queued);
        assert!(matches!(vp.transcript[1].kind, TranscriptKind::Assistant));
        assert!(matches!(vp.transcript[2].kind, TranscriptKind::ToolCall));
        assert!(matches!(vp.transcript[3].kind, TranscriptKind::ToolResult));
        assert!(matches!(vp.transcript[4].kind, TranscriptKind::Step));
        assert!(matches!(vp.transcript[5].kind, TranscriptKind::System));
        assert!(matches!(vp.transcript[6].kind, TranscriptKind::Error));
        assert!(matches!(vp.transcript[7].kind, TranscriptKind::Steer));

        let frame = vp.render_frame();
        // Yellow bold ❯ for user, cyan ▎ for assistant.
        assert!(
            frame.contains("\x1b[1;33m❯\x1b[0m"),
            "user gutter missing/yellow-wrong:\n{}",
            frame
        );
        assert!(
            frame.contains("\x1b[36m▎\x1b[0m"),
            "assistant gutter missing/cyan-wrong:\n{}",
            frame
        );
        // Dim yellow ⚙ for tool calls, green ✓ for results, dim ↪ for steers.
        assert!(
            frame.contains("\x1b[2;33m⚙\x1b[0m"),
            "tool-call gutter missing:\n{}",
            frame
        );
        assert!(
            frame.contains("\x1b[32m✓\x1b[0m"),
            "tool-result gutter missing:\n{}",
            frame
        );
        assert!(
            frame.contains("\x1b[90m↪\x1b[0m"),
            "steer gutter missing:\n{}",
            frame
        );
        for text in [
            "hello user",
            "hello assistant",
            "read_file src/main.rs",
            "tool result text",
            "── Step 1 ──",
            "system note",
            "something broke",
            "steer text",
        ] {
            assert!(
                frame.contains(text),
                "missing entry text {:?}:\n{}",
                text,
                frame
            );
        }
    }

    #[test]
    fn test_assistant_entry_renders_markdown() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        let idx = vp.begin_assistant();
        vp.append_assistant_delta(idx, "# Title\n\n```rust\ncode\n```");
        vp.finalize_assistant(idx);

        // Raw source is retained (for resize re-render) and a cols-keyed
        // rendered cache was populated by finalization.
        assert!(vp.transcript[idx].source.contains("# Title"));
        assert!(
            matches!(&vp.transcript[idx].rendered, Some((80, _))),
            "finalize must cache rendered lines at cols=80"
        );

        let frame = vp.render_frame();
        // Renderer emits "\x1b[1;34m# Title\x1b[0m" for `#` headings and
        // "\x1b[1;36m┌─ rust ──\x1b[0m" for fenced code (tui_markdown.rs).
        assert!(
            frame.contains("\x1b[1;34m# Title\x1b[0m"),
            "rendered heading ANSI missing:\n{}",
            frame
        );
        assert!(
            frame.contains("┌─ rust"),
            "code box header missing:\n{}",
            frame
        );
        assert!(
            frame.lines().any(|l| strip_ansi(l).contains("│ code")),
            "code body missing:\n{}",
            frame
        );
        // Not raw: no bare "# Title" line (rendered line carries the gutter).
        assert!(
            !frame.contains("\n# Title\n"),
            "raw markdown heading leaked into frame:\n{}",
            frame
        );
        assert!(
            frame.lines().all(|l| strip_ansi(l) != "# Title"),
            "heading rendered as a bare raw line:\n{}",
            frame
        );
    }

    #[test]
    fn test_preformatted_lines_not_rewrapped() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 40, rows: 24 });
        let long_code = "x".repeat(80);
        let source = format!("Intro\n\n```rust\n{}\nshort\n```", long_code);
        let idx = vp.begin_assistant();
        vp.append_assistant_delta(idx, source);
        vp.finalize_assistant(idx);

        let lines = vp.wrapped_transcript();
        let stripped: Vec<String> = lines.iter().map(|l| strip_ansi(l)).collect();
        // The 80-char code line stays on ONE line (clipped), never rewrapped:
        // code `│` lines == source code lines (2), and box-related lines
        // (header ┌ + code lines + footer └) == code lines + 2 borders.
        let code_lines = stripped.iter().filter(|l| l.contains('│')).count();
        assert_eq!(code_lines, 2, "code lines rewrapped:\n{:?}", stripped);
        let box_lines = stripped
            .iter()
            .filter(|l| l.contains('│') || l.contains('┌') || l.contains('└'))
            .count();
        assert_eq!(
            box_lines, 4,
            "expected 2 code lines + 2 borders:\n{:?}",
            stripped
        );
        let long_line_count = stripped
            .iter()
            .filter(|l| l.contains(&"x".repeat(20)))
            .count();
        assert_eq!(
            long_line_count, 1,
            "long code line split across lines:\n{:?}",
            stripped
        );
        assert!(stripped.iter().any(|l| l.contains("┌─ rust")));
        assert!(stripped.iter().any(|l| l.contains('└')));
        for line in &stripped {
            assert!(
                str_display_width(line) <= 40,
                "line overflows 40 cols: {:?}",
                line
            );
        }
    }

    #[test]
    fn test_scroll_position_preserved_on_append() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 40, rows: 12 });
        for i in 0..25 {
            vp.push_transcript(format!("line {}", i));
        }
        vp.scroll_up(5);
        assert_eq!(vp.scroll_offset, 5);

        let first_visible = |vp: &TuiViewport| -> String {
            let frame = vp.render_frame();
            let lines: Vec<String> = frame.lines().map(strip_ansi).collect();
            // 3 banner rows precede the transcript region.
            lines[3].clone()
        };
        let before_first = first_visible(&vp);
        assert!(
            before_first.contains("line"),
            "unexpected first line: {:?}",
            before_first
        );

        for i in 25..30 {
            vp.push_transcript(format!("line {}", i));
        }

        // Offset grew by the lines appended below the viewport, and the
        // absolute reading position (first visible line) is unchanged.
        assert_eq!(vp.scroll_offset, 10);
        assert_eq!(first_visible(&vp), before_first);
        // Unseen-lines indicator surfaces as the scroll-to-bottom button.
        assert!(
            vp.render_frame().contains(" ▼ "),
            "missing scroll-to-bottom button: {:?}",
            vp.render_frame()
        );
    }

    #[test]
    fn test_busy_status_ticks() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.set_busy_activity(AgentPhase::WaitingForModel, Some("qwen".to_string()));
        assert!(vp.busy_activity.is_some());
        assert!(vp.render_frame().contains("waiting_for_model"));

        // Inject a start instant in the past so elapsed is deterministic
        // (not timing-flaky): format_status_line uses started_at.elapsed().
        if let Some(busy) = vp.busy_activity.as_mut() {
            busy.started_at = Instant::now() - Duration::from_millis(2500);
        }
        let frame0 = vp.render_frame();
        assert!(frame0.contains("(2.5s)"), "elapsed missing:\n{}", frame0);
        assert!(
            !frame0.contains("(0.0s)"),
            "frozen 0.0s elapsed:\n{}",
            frame0
        );
        let glyph0 = LiveActivityState::SPINNER_FRAMES[vp.busy_activity.as_ref().unwrap().frame];
        let status0: Vec<String> = vp.status_lines().clone();

        vp.tick_activity();
        vp.tick_activity();

        let glyph1 = LiveActivityState::SPINNER_FRAMES[vp.busy_activity.as_ref().unwrap().frame];
        assert_ne!(glyph0, glyph1, "spinner frame must advance on tick");
        let status1 = vp.status_lines();
        assert_ne!(status0, status1, "status line must change after ticks");
        assert!(
            status1.iter().any(|l| l.contains(glyph1)),
            "ticked glyph {:?} missing from status: {:?}",
            glyph1,
            status1
        );

        // Elapsed also advances deterministically via the injected instant.
        if let Some(busy) = vp.busy_activity.as_mut() {
            busy.started_at = Instant::now() - Duration::from_millis(65_250);
        }
        let frame1 = vp.render_frame();
        assert!(
            frame1.contains("(1m 05s)"),
            "elapsed 1m05s missing:\n{}",
            frame1
        );
        assert!(!frame1.contains("(0.0s)"));

        vp.clear_busy_activity();
        assert!(vp.busy_activity.is_none());
        assert!(!vp.render_frame().contains("waiting_for_model"));
    }

    #[test]
    fn test_queued_user_entry_flips_to_started() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        let idx = vp.push_user("do the thing");
        assert!(vp.transcript[idx].queued);
        let frame = vp.render_frame();
        assert!(
            frame.contains("…queued"),
            "queued suffix missing:\n{}",
            frame
        );
        assert!(frame.contains("\x1b[1;33m❯\x1b[0m"));

        vp.mark_user_started(idx);
        assert!(!vp.transcript[idx].queued);
        let frame = vp.render_frame();
        assert!(
            !frame.contains("…queued"),
            "queued suffix must clear:\n{}",
            frame
        );
        assert!(frame.contains("do the thing"));
    }

    #[test]
    fn test_resize_rerenders_assistant_from_source() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        let idx = vp.begin_assistant();
        vp.append_assistant_delta(idx, "# Title\n\n```rust\ncode\n```");
        vp.finalize_assistant(idx);
        assert!(matches!(&vp.transcript[idx].rendered, Some((80, _))));

        vp.on_resize(40, 24);
        assert!(
            matches!(&vp.transcript[idx].rendered, Some((40, _))),
            "resize must re-render assistant cache at new cols"
        );
        let frame = vp.render_frame();
        assert!(frame.contains("\x1b[1;34m# Title\x1b[0m"));
        assert!(frame.contains("┌─ rust"));
    }

    #[test]
    fn test_steer_key_empty_draft_promotes_queued_prompt() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.busy = true;
        vp.queued_count = 2;
        let idx1 = vp.push_user("queued prompt 1");
        let idx2 = vp.push_user("queued prompt 2");

        // Empty-draft Ctrl+Enter while busy with queued prompts
        let key = KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let action = vp.handle_key_event(key);
        assert!(
            matches!(action, EditorAction::PromoteQueuedSteer),
            "empty-draft steer key while busy+queued should promote"
        );

        // Alt+Enter and F2 with empty draft also promote when busy+queued
        assert!(matches!(
            vp.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            EditorAction::PromoteQueuedSteer
        ));
        assert!(matches!(
            vp.handle_key_event(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)),
            EditorAction::PromoteQueuedSteer
        ));

        // Promoting mutates only the first queued entry to Steer
        assert!(vp.promote_first_queued_to_steer());
        assert!(
            matches!(vp.transcript[idx1].kind, TranscriptKind::Steer),
            "first queued entry should be promoted to Steer"
        );
        assert!(
            !vp.transcript[idx1].queued,
            "promoted entry should not be queued"
        );
        assert!(
            matches!(vp.transcript[idx2].kind, TranscriptKind::User),
            "second entry should remain User"
        );
        assert!(
            vp.transcript[idx2].queued,
            "second entry should still be queued"
        );

        // Empty-draft Ctrl+Enter while busy but no queued prompts
        vp.queued_count = 0;
        vp.transcript[idx2].queued = false;
        let action2 = vp.handle_key_event(key);
        assert!(
            matches!(action2, EditorAction::Continue),
            "empty-draft steer key with no queued prompts should be no-op"
        );
    }

    #[test]
    fn test_handle_action_promote_queued_steer() {
        use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.busy = true;
        vp.queued_count = 2;
        let idx1 = vp.push_user("queued prompt 1");
        let idx2 = vp.push_user("queued prompt 2");

        let mut state = UiLoopState::new();
        state.queued_count = 2;

        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();

        // Trigger PromoteQueuedSteer via key event
        let key = KeyEvent {
            code: KeyCode::Enter,
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let action = vp.handle_key_event(key);
        assert!(matches!(action, EditorAction::PromoteQueuedSteer));

        let should_exit = state.handle_action(&mut vp, action, &cmd_tx);
        assert!(!should_exit);
        assert_eq!(state.queued_count, 1, "queued_count should decrement");
        assert_eq!(vp.queued_count, 1, "viewport queued_count should sync");

        // Verify transcript changes
        assert!(
            matches!(vp.transcript[idx1].kind, TranscriptKind::Steer),
            "first queued entry promoted to Steer"
        );
        assert!(!vp.transcript[idx1].queued);
        assert!(
            matches!(vp.transcript[idx2].kind, TranscriptKind::User),
            "second entry still User"
        );
        assert!(vp.transcript[idx2].queued);

        // Verify command sent
        let cmd = cmd_rx.try_recv().unwrap();
        assert!(matches!(cmd, UiCmd::PromoteQueuedToSteer));
    }

    #[test]
    fn test_banner_scrolls_out_when_transcript_fills_viewport() {
        let mut vp = TuiViewport::new("Test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("hello");
        // Short transcript: jellyfish banner is visible at the top.
        let initial = vp.render_frame();
        assert!(
            initial.contains('╭'),
            "banner top border should be visible initially"
        );
        assert!(initial.contains("hello"));

        // Push enough lines to exceed terminal height: banner scrolls off top.
        for i in 0..40 {
            vp.push_transcript(format!("response line {}", i));
        }
        let filled = vp.render_frame();
        assert!(
            !filled.contains('╭'),
            "banner should scroll off top when conversation fills viewport"
        );
        assert!(filled.contains("response line 39"));

        // Scrolling all the way up brings the banner back into view.
        vp.scroll_up(vp.max_scroll_offset());
        let scrolled_top = vp.render_frame();
        assert!(
            scrolled_top.contains('╭'),
            "scrolling up to top should reveal the banner again"
        );
    }

    #[test]
    fn test_ctrl_end_scrolls_to_bottom() {
        let mut vp = TuiViewport::new("test", TerminalSize { cols: 80, rows: 24 });
        vp.push_transcript("hello");
        vp.push_transcript("world");
        for i in 0..40 {
            vp.push_transcript(format!("line {}", i));
        }
        vp.scroll_up(10);
        assert!(vp.scroll_offset > 0);

        // Ctrl+End scrolls to bottom
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(vp.scroll_offset, 0);

        // Shift+End scrolls to bottom
        vp.scroll_up(10);
        assert!(vp.scroll_offset > 0);
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(vp.scroll_offset, 0);

        // Alt+End scrolls to bottom
        vp.scroll_up(10);
        assert!(vp.scroll_offset > 0);
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::ALT));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(vp.scroll_offset, 0);

        // Ctrl+Down scrolls to bottom
        vp.scroll_up(10);
        assert!(vp.scroll_offset > 0);
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(vp.scroll_offset, 0);

        // Plain End with empty input buffer and scrolled up scrolls to bottom
        vp.scroll_up(10);
        assert!(vp.scroll_offset > 0);
        let action = vp.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(action, EditorAction::Redraw);
        assert_eq!(vp.scroll_offset, 0);

        // Plain End with NON-EMPTY input buffer should NOT scroll to bottom
        vp.scroll_up(5);
        assert!(vp.scroll_offset > 0);
        vp.editor.insert_str("some text");
        vp.sync_from_editor();
        let action2 = vp.handle_key_event(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(action2, EditorAction::Redraw);
        assert!(vp.scroll_offset > 0);
    }

    #[test]
    fn test_scroll_bottom_button_hover_tooltip_and_click() {
        let mut vp = TuiViewport::new(
            "test",
            TerminalSize {
                cols: 120,
                rows: 24,
            },
        );
        vp.push_transcript("hello");
        vp.push_transcript("world");
        for i in 0..40 {
            vp.push_transcript(format!("line {}", i));
        }
        vp.scroll_up(10);

        let (r, c0, c1) = vp.scroll_bottom_button_rect().unwrap();

        // Button should be centered (around cols/2)
        let cols = 120;
        let expected_start = (cols - 3) / 2;
        assert_eq!(c0, expected_start as u16, "button should be centered");
        assert_eq!(c1, (expected_start + 3) as u16, "button width should be 3");

        // Button should be on Separator 1 (above the prompt), not Separator 2
        let (start, end) = vp.visible_range(vp.banner_height() + vp.wrapped_transcript().len());
        let sep1_row = (end - start) as u16;
        assert_eq!(
            r, sep1_row,
            "button should be on Separator 1 (above prompt)"
        );

        // Render should show the button without "new" text
        let rendered = vp.render_frame();
        assert!(rendered.contains(" ▼ "), "button should render ▼");
        assert!(
            !rendered.contains("↓ new"),
            "button should not contain 'new' text"
        );

        // Hover over button
        let moved = vp.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Moved,
            row: r,
            column: c0,
            modifiers: KeyModifiers::NONE,
        });
        assert!(moved);
        assert!(vp.hover_scroll_bottom);

        // Render should show tooltip on hover, on the row ABOVE the button
        let rendered_hover = vp.render_frame();
        let frame_lines: Vec<&str> = rendered_hover.lines().collect();
        assert!(r > 0, "button row must be > 0 for tooltip to appear above");
        let row_above = frame_lines[(r - 1) as usize];
        assert!(
            row_above.contains("scroll to bottom (Ctrl+End)"),
            "tooltip should appear on the row above the button when hovered"
        );
        // Separator 1 line should still contain the button and dashes, not the tooltip
        let sep1_line = frame_lines[r as usize];
        assert!(
            sep1_line.contains(" ▼ "),
            "Separator 1 should still contain the button when hovered"
        );
        assert!(
            sep1_line.contains("─"),
            "Separator 1 should still contain dashes when hovered"
        );
        assert!(
            !sep1_line.contains("scroll to bottom"),
            "tooltip should NOT replace the separator line itself"
        );

        // Move away
        let moved_away = vp.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Moved,
            row: r,
            column: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert!(moved_away);
        assert!(!vp.hover_scroll_bottom);

        // Move back and click
        vp.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Moved,
            row: r,
            column: c0,
            modifiers: KeyModifiers::NONE,
        });
        let clicked = vp.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            row: r,
            column: c0,
            modifiers: KeyModifiers::NONE,
        });
        assert!(clicked);
        assert_eq!(vp.scroll_offset, 0);
        assert!(!vp.hover_scroll_bottom);
    }

    #[test]
    fn test_user_turn_separator_between_sections() {
        let size = TerminalSize { cols: 80, rows: 24 };
        let mut vp = TuiViewport::new("test".to_string(), size);
        vp.append_entry(TranscriptEntry::new(
            TranscriptKind::User,
            "first prompt".to_string(),
        ));
        vp.append_entry(TranscriptEntry::new(
            TranscriptKind::Assistant,
            "first answer".to_string(),
        ));
        vp.append_entry(TranscriptEntry::new(
            TranscriptKind::User,
            "second prompt".to_string(),
        ));
        vp.append_entry(TranscriptEntry::new(
            TranscriptKind::Assistant,
            "second answer".to_string(),
        ));
        vp.append_entry(TranscriptEntry::new(
            TranscriptKind::Steer,
            "steer input".to_string(),
        ));

        let wrapped = vp.wrapped_transcript();

        // First user message should NOT have a separator before it
        // (the jellyfish banner already provides a bottom border)
        assert!(
            !wrapped[0].contains("─"),
            "first user message should not have separator before it"
        );

        // Find the second user message and verify separator is before it
        let second_user_idx = wrapped
            .iter()
            .position(|line| line.contains("second prompt"));
        assert!(
            second_user_idx.is_some(),
            "second user message should be in wrapped transcript"
        );
        let second_user_idx = second_user_idx.unwrap();
        assert!(
            second_user_idx > 0,
            "second user message should not be at index 0"
        );
        assert!(
            wrapped[second_user_idx - 1].contains("─"),
            "separator line should appear before second user message"
        );

        // Find the steer entry and verify separator is before it
        let steer_idx = wrapped.iter().position(|line| line.contains("steer input"));
        assert!(
            steer_idx.is_some(),
            "steer entry should be in wrapped transcript"
        );
        let steer_idx = steer_idx.unwrap();
        assert!(steer_idx > 0, "steer entry should not be at index 0");
        assert!(
            wrapped[steer_idx - 1].contains("─"),
            "separator line should appear before steer entry"
        );
    }

    #[test]
    fn test_esc_closes_inspector_without_cancelling_turn() {
        let mut vp = TuiViewport::new("test", TerminalSize { cols: 80, rows: 24 });
        vp.set_turn_running(true);
        vp.subagent_panel.inspected_id = Some("sub-1".to_string());

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(action, EditorAction::Redraw);
        assert!(vp.subagent_panel.inspected_id.is_none());
        assert!(vp.busy);
    }

    #[test]
    fn test_ctrl_b_toggles_subagent_panel() {
        let mut vp = TuiViewport::new("test", TerminalSize { cols: 80, rows: 24 });
        assert!(!vp.subagent_panel.visible);

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(action, EditorAction::Redraw);
        assert!(vp.subagent_panel.visible);

        let action = vp.handle_key_event(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(action, EditorAction::Redraw);
        assert!(!vp.subagent_panel.visible);
    }

    #[test]
    fn test_tui_viewport_plan_rendering_and_narrow_width() {
        use crate::plan::{PlanPriority, PlanStep, PlanStepStatus};

        let mut vp = TuiViewport::new("test", TerminalSize { cols: 80, rows: 24 });
        assert!(vp.plan_lines().is_empty(), "empty plan should auto-hide");

        let mut state = UiLoopState::new();
        state.apply_update(
            &mut vp,
            UiUpdate::Agent(AgentEvent::PlanUpdated {
                explanation: Some("Executing steps".to_string()),
                steps: vec![
                    PlanStep {
                        content: "Step 1".to_string(),
                        status: PlanStepStatus::Completed,
                        priority: PlanPriority::High,
                    },
                    PlanStep {
                        content: "Step 2".to_string(),
                        status: PlanStepStatus::Completed,
                        priority: PlanPriority::Medium,
                    },
                    PlanStep {
                        content: "Step 3".to_string(),
                        status: PlanStepStatus::InProgress,
                        priority: PlanPriority::Medium,
                    },
                    PlanStep {
                        content: "Step 4".to_string(),
                        status: PlanStepStatus::Skipped,
                        priority: PlanPriority::Low,
                    },
                    PlanStep {
                        content: "Step 5".to_string(),
                        status: PlanStepStatus::Failed,
                        priority: PlanPriority::High,
                    },
                ],
                plan_revision: 1,
            }),
        );

        let lines = vp.plan_lines();
        assert_eq!(lines.len(), 6);
        assert!(lines[0].contains("Plan (2/5)"));
        assert!(lines[1].contains("[✓] Step 1"));
        assert!(lines[3].contains("[▶] Step 3"));
        assert!(lines[4].contains("[-] Step 4"));
        assert!(lines[5].contains("[✗] Step 5"));

        // Narrow terminal must not panic and must fit within cols
        vp.on_resize(20, 12);
        let frame = vp.render_frame();
        assert!(frame.contains("Plan (2/5)"));

        // Toggle visibility hides the plan panel
        vp.toggle_plan_visible();
        assert!(vp.plan_lines().is_empty());
    }

    #[test]
    fn test_tui_plan_lines_sanitizes_ansi_and_newlines() {
        use crate::plan::{PlanPriority, PlanStep, PlanStepStatus};

        let mut vp = TuiViewport::new("test", TerminalSize { cols: 80, rows: 24 });
        vp.set_plan_state(Some(crate::plan::PlanState {
            explanation: Some("\x1b[31mbad\nexpl".to_string()),
            steps: vec![PlanStep {
                content: "\x1b[31mInjected\x1b[0m\nLine2\r\n\x1b]0;title\x07Tail".to_string(),
                status: PlanStepStatus::InProgress,
                priority: PlanPriority::High,
            }],
            plan_revision: 1,
        }));

        let lines = vp.plan_lines();
        assert_eq!(lines.len(), 2);
        let step_line = &lines[1];
        assert!(
            !step_line.contains('\n') && !step_line.contains('\r'),
            "rendered step must be single-line: {step_line:?}"
        );
        assert!(
            !step_line.contains("\x1b[31m") && !step_line.contains("\x1b]0;"),
            "injected escape sequences must be stripped: {step_line:?}"
        );
        assert_eq!(strip_ansi(step_line), "  [▶] Injected Line2 Tail");
    }

    #[test]
    fn test_tui_plan_lines_capped_and_hidden_on_short_viewport() {
        use crate::plan::{PlanPriority, PlanStep, PlanStepStatus};

        let mut vp = TuiViewport::new("test", TerminalSize { cols: 80, rows: 24 });
        let steps: Vec<PlanStep> = (1..=6)
            .map(|i| PlanStep {
                content: format!("Step {i}"),
                status: PlanStepStatus::Pending,
                priority: PlanPriority::Medium,
            })
            .collect();
        vp.set_plan_state(Some(crate::plan::PlanState {
            explanation: None,
            steps,
            plan_revision: 1,
        }));

        // Short terminal: 9 rows -> 2 separators + 1 prompt + 1 status + 2 min transcript = 6 reserved
        // leaving at most 3 rows for the plan panel and >= 2 transcript rows.
        vp.on_resize(80, 9);
        assert!(vp.plan_lines().len() <= 3);
        assert!(vp.available_transcript_rows() >= 2);

        // Ultra-short terminal: 6 rows -> plan panel hides completely so transcript isn't starved.
        vp.on_resize(80, 6);
        assert!(vp.plan_lines().is_empty());
        assert!(vp.available_transcript_rows() >= 2);
    }
}
