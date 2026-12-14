//! Syntax highlighting via syntect (Sublime Text syntax definitions).
//!
//! Uses `default-fancy` feature for pure-Rust regex (no onig/C dependency).
//! Theme: base16-ocean.dark (swap the THEME constant to change).
//!
//! Performance note: highlighting runs once per code block at finalization
//! (results cached per entry by the transcript layer). syntect's fancy-regex
//! is slow in DEBUG builds — expected, fine for release binaries.

use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::{as_24_bit_terminal_escaped, LinesWithEndings};

const THEME: &str = "base16-ocean.dark";

fn syntax_set() -> &'static SyntaxSet {
    static SS: OnceLock<SyntaxSet> = OnceLock::new();
    SS.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme() -> &'static Theme {
    static T: OnceLock<Theme> = OnceLock::new();
    let ts = ThemeSet::load_defaults();
    T.get_or_init(|| ts.themes[THEME].clone())
}

/// Highlight a complete code block, returning one ANSI-escaped line per input line.
/// Unknown languages pass through unchanged (byte-identical).
pub fn highlight_block(lang: &str, code: &str) -> Vec<String> {
    let ss = syntax_set();
    let syntax = ss.find_syntax_by_token(lang);
    let Some(syntax) = syntax else {
        return code.lines().map(|l| l.to_string()).collect();
    };

    let mut lines = Vec::new();
    let mut highlighter = HighlightLines::new(syntax, theme());
    for line in LinesWithEndings::from(code) {
        let ranges = highlighter.highlight(line, ss);
        let escaped = as_24_bit_terminal_escaped(&ranges, false);
        // as_24_bit_terminal_escaped includes the line's newline; trim exactly one
        // to keep output line count aligned with input.
        let trimmed = if escaped.ends_with('\n') {
            escaped[..escaped.len() - 1].to_string()
        } else {
            escaped
        };
        lines.push(trimmed);
    }
    lines
}

/// Single-line highlight (convenience wrapper for callers that still use it).
pub fn highlight_line(lang: &str, line: &str) -> String {
    let block = highlight_block(lang, line);
    block.into_iter().next().unwrap_or_else(|| line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_ansi(s: &str) -> bool {
        s.contains('\x1b')
    }

    #[test]
    fn rust_highlights() {
        let lines = highlight_block("rust", "let x = 42;");
        assert_eq!(lines.len(), 1);
        assert!(has_ansi(&lines[0]));
        assert!(lines[0].contains("42"));
    }

    #[test]
    fn python_highlights() {
        let lines = highlight_block("python", "def foo(): return None");
        assert_eq!(lines.len(), 1);
        assert!(has_ansi(&lines[0]));
    }

    #[test]
    fn javascript_highlights() {
        let lines = highlight_block("js", "const x = 1;");
        assert_eq!(lines.len(), 1);
        assert!(has_ansi(&lines[0]));
    }

    #[test]
    fn bash_highlights() {
        let lines = highlight_block("bash", "if [ -f file ]; then echo yes; fi");
        assert_eq!(lines.len(), 1);
        assert!(has_ansi(&lines[0]));
    }

    #[test]
    fn json_highlights() {
        let lines = highlight_block("json", "{\"name\": \"Alice\"}");
        assert_eq!(lines.len(), 1);
        assert!(has_ansi(&lines[0]));
    }

    #[test]
    fn html_highlights() {
        let lines = highlight_block("html", "<div class=\"test\">Hello</div>");
        assert_eq!(lines.len(), 1);
        assert!(has_ansi(&lines[0]));
    }

    #[test]
    fn go_highlights() {
        let lines = highlight_block("go", "package main\nfunc main() {}");
        assert_eq!(lines.len(), 2);
        assert!(has_ansi(&lines[0]));
        assert!(has_ansi(&lines[1]));
    }

    #[test]
    fn yaml_highlights() {
        let lines = highlight_block("yaml", "name: Alice\nage: 30");
        assert_eq!(lines.len(), 2);
        assert!(has_ansi(&lines[0]));
        assert!(has_ansi(&lines[1]));
    }

    #[test]
    fn unknown_lang_passthrough() {
        let lines = highlight_block("brainfuck", "hello world");
        assert_eq!(lines, vec!["hello world"]);
        let lines = highlight_block("", "hello world");
        assert_eq!(lines, vec!["hello world"]);
    }

    #[test]
    fn multiline_python_string() {
        // Triple-quoted string spanning 3 lines — all lines should be highlighted
        let code = "s = \"\"\"\nline one\nline two\n\"\"\"";
        let lines = highlight_block("python", code);
        assert_eq!(lines.len(), 4);
        for line in &lines {
            assert!(has_ansi(line), "line should have ANSI: {line:?}");
        }
    }

    #[test]
    fn highlight_line_wrapper() {
        let result = highlight_line("rust", "let x = 42;");
        assert!(has_ansi(&result));
        assert!(result.contains("42"));
    }
}
