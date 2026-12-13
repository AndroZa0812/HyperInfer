//! Line-local syntax highlighting for TUI code fences.
//!
//! Hand-rolled, zero-dependency tokenizer that emits ANSI SGR spans.
//! Each line is processed independently (no multi-line string tracking).
//! Python triple-quoted strings are handled heuristically per-line.
//!
//! Colors: comments=gray(90), strings=green(32), numbers=cyan(36),
//! keywords=bold magenta(1;35), json/toml keys=bold yellow(1;33),
//! json booleans/null=bold purple(1;35).

use std::collections::HashSet;

const RESET: &str = "\x1b[0m";
const COMMENT: &str = "\x1b[90m";
const STRING: &str = "\x1b[32m";
const NUMBER: &str = "\x1b[36m";
const KEYWORD: &str = "\x1b[1;35m";
const KEY: &str = "\x1b[1;33m";

/// Highlight a single line of code for the given language.
/// Unknown languages return the line unchanged.
pub fn highlight_line(lang: &str, line: &str) -> String {
    match lang.to_lowercase().as_str() {
        "rust" => highlight_rust(line),
        "python" | "py" => highlight_python(line),
        "javascript" | "typescript" | "js" | "ts" => highlight_js(line),
        "bash" | "sh" | "shell" => highlight_bash(line),
        "json" => highlight_json(line),
        "toml" => highlight_toml(line),
        _ => line.to_string(),
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn highlight_rust(line: &str) -> String {
    let keywords = HashSet::from([
        "fn", "let", "mut", "pub", "match", "if", "else", "for", "while", "impl", "struct", "enum",
        "use", "mod", "return", "async", "await", "move", "where", "type", "trait", "const",
        "static", "unsafe", "dyn",
    ]);
    let mut out = String::with_capacity(line.len() + 128);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            out.push_str(COMMENT);
            out.push_str(&line[i..]);
            out.push_str(RESET);
            break;
        }
        if chars[i] == '"' {
            out.push_str(STRING);
            out.push('"');
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i]);
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push('"');
                i += 1;
            }
            out.push_str(RESET);
        } else if chars[i].is_ascii_digit()
            || (chars[i] == '0'
                && i + 1 < chars.len()
                && (chars[i + 1] == 'x' || chars[i + 1] == 'X'))
        {
            out.push_str(NUMBER);
            // Handle hex prefix: consume '0' and 'x'/'X' before hex digits
            if chars[i] == '0'
                && i + 1 < chars.len()
                && (chars[i + 1] == 'x' || chars[i + 1] == 'X')
            {
                out.push(chars[i]);
                out.push(chars[i + 1]);
                i += 2;
            }
            while i < chars.len() && (chars[i].is_ascii_hexdigit() || chars[i] == '_') {
                out.push(chars[i]);
                i += 1;
            }
            out.push_str(RESET);
        } else if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if keywords.contains(word.as_str()) {
                out.push_str(KEYWORD);
                out.push_str(&word);
                out.push_str(RESET);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn highlight_python(line: &str) -> String {
    let keywords = HashSet::from([
        "def", "class", "if", "elif", "else", "for", "while", "import", "from", "return", "with",
        "as", "try", "except", "finally", "lambda", "yield", "async", "await", "pass", "break",
        "continue", "raise", "in", "is", "not", "and", "or", "None", "True", "False",
    ]);
    let mut out = String::with_capacity(line.len() + 128);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '#' {
            out.push_str(COMMENT);
            out.push_str(&line[i..]);
            out.push_str(RESET);
            break;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let quote = chars[i];
            out.push_str(STRING);
            out.push(quote);
            i += 1;
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i]);
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push(quote);
                i += 1;
            }
            out.push_str(RESET);
        } else if chars[i].is_ascii_digit() {
            out.push_str(NUMBER);
            while i < chars.len()
                && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == '_')
            {
                out.push(chars[i]);
                i += 1;
            }
            out.push_str(RESET);
        } else if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if keywords.contains(word.as_str()) {
                out.push_str(KEYWORD);
                out.push_str(&word);
                out.push_str(RESET);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn highlight_bash(line: &str) -> String {
    let keywords = HashSet::from([
        "if", "then", "else", "fi", "for", "while", "do", "done", "case", "esac", "function",
        "echo", "export", "local", "return", "source", "set",
    ]);
    let mut out = String::with_capacity(line.len() + 128);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '#' {
            out.push_str(COMMENT);
            out.push_str(&line[i..]);
            out.push_str(RESET);
            break;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let quote = chars[i];
            out.push_str(STRING);
            out.push(quote);
            i += 1;
            while i < chars.len() && chars[i] != quote {
                out.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                out.push(quote);
                i += 1;
            }
            out.push_str(RESET);
        } else if chars[i].is_ascii_digit() {
            out.push_str(NUMBER);
            while i < chars.len() && chars[i].is_ascii_digit() {
                out.push(chars[i]);
                i += 1;
            }
            out.push_str(RESET);
        } else if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if keywords.contains(word.as_str()) {
                out.push_str(KEYWORD);
                out.push_str(&word);
                out.push_str(RESET);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn highlight_json(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 128);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' {
            out.push_str(STRING);
            out.push('"');
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i]);
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push('"');
                i += 1;
            }
            out.push_str(RESET);
            // Check if this string is a key (followed by optional whitespace then :)
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == ':' {
                // Re-wrap as key
                let last_reset = out.rfind(RESET).unwrap();
                let before = &out[..last_reset];
                let after = &out[last_reset + RESET.len()..];
                out = format!("{}{}{}{}{}", before, KEY, after, RESET, "");
            }
        } else if chars[i].is_ascii_digit() || chars[i] == '-' {
            out.push_str(NUMBER);
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || chars[i] == '-'
                    || chars[i] == 'e'
                    || chars[i] == 'E'
                    || chars[i] == '+')
            {
                out.push(chars[i]);
                i += 1;
            }
            out.push_str(RESET);
        } else if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if word == "true" || word == "false" || word == "null" {
                out.push_str(KEYWORD);
                out.push_str(&word);
                out.push_str(RESET);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn highlight_toml(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 128);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '#' {
            out.push_str(COMMENT);
            out.push_str(&line[i..]);
            out.push_str(RESET);
            break;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let quote = chars[i];
            out.push_str(STRING);
            out.push(quote);
            i += 1;
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i]);
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push(quote);
                i += 1;
            }
            out.push_str(RESET);
            // Check if this string is a key (followed by optional whitespace then =)
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '=' {
                let last_reset = out.rfind(RESET).unwrap();
                let before = &out[..last_reset];
                let after = &out[last_reset + RESET.len()..];
                out = format!("{}{}{}{}{}", before, KEY, after, RESET, "");
            }
        } else if chars[i].is_ascii_digit() || chars[i] == '-' {
            out.push_str(NUMBER);
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || chars[i] == '-'
                    || chars[i] == '_')
            {
                out.push(chars[i]);
                i += 1;
            }
            out.push_str(RESET);
        } else if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            // Check if this word is a key (followed by optional whitespace then =)
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == '=' {
                out.push_str(KEY);
                out.push_str(&word);
                out.push_str(RESET);
            } else if word == "true" || word == "false" {
                out.push_str(KEYWORD);
                out.push_str(&word);
                out.push_str(RESET);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn highlight_js(line: &str) -> String {
    let keywords = HashSet::from([
        "function",
        "const",
        "let",
        "var",
        "if",
        "else",
        "for",
        "while",
        "return",
        "class",
        "import",
        "export",
        "from",
        "async",
        "await",
        "new",
        "typeof",
        "try",
        "catch",
        "finally",
        "switch",
        "case",
        "break",
        "continue",
        "this",
        "super",
        "extends",
        "interface",
        "type",
        "enum",
    ]);
    let mut out = String::with_capacity(line.len() + 128);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            out.push_str(COMMENT);
            out.push_str(&line[i..]);
            out.push_str(RESET);
            break;
        }
        if chars[i] == '"' || chars[i] == '\'' || chars[i] == '`' {
            let quote = chars[i];
            out.push_str(STRING);
            out.push(quote);
            i += 1;
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i]);
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            if i < chars.len() {
                out.push(quote);
                i += 1;
            }
            out.push_str(RESET);
        } else if chars[i].is_ascii_digit() {
            out.push_str(NUMBER);
            while i < chars.len()
                && (chars[i].is_ascii_digit() || chars[i] == '.' || chars[i] == '_')
            {
                out.push(chars[i]);
                i += 1;
            }
            out.push_str(RESET);
        } else if is_word_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if keywords.contains(word.as_str()) {
                out.push_str(KEYWORD);
                out.push_str(&word);
                out.push_str(RESET);
            } else {
                out.push_str(&word);
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_keywords_highlighted() {
        let result = highlight_line("rust", "fn main() { let x = 42; }");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("fn"));
        assert!(result.contains("let"));
    }

    #[test]
    fn rust_string_green() {
        let result = highlight_line("rust", "let s = \"hello\";");
        assert!(result.contains(STRING));
        assert!(result.contains("hello"));
    }

    #[test]
    fn rust_number_cyan() {
        let result = highlight_line("rust", "let x = 42;");
        assert!(result.contains(NUMBER));
        assert!(result.contains("42"));
    }

    #[test]
    fn rust_hex_literal_lowercase() {
        let result = highlight_line("rust", "let n = 0x42;");
        assert!(result.contains(NUMBER));
        // Full literal must be inside one cyan span
        let parts: Vec<&str> = result.split(NUMBER).collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[1].contains("0x42"));
    }

    #[test]
    fn rust_hex_literal_uppercase() {
        let result = highlight_line("rust", "let n = 0X2A;");
        assert!(result.contains(NUMBER));
        let parts: Vec<&str> = result.split(NUMBER).collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[1].contains("0X2A"));
    }

    #[test]
    fn rust_plain_zero_still_works() {
        let result = highlight_line("rust", "let x = 0;");
        assert!(result.contains(NUMBER));
        let parts: Vec<&str> = result.split(NUMBER).collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[1].contains("0"));
    }

    #[test]
    fn rust_comment_gray() {
        let result = highlight_line("rust", "let x = 1; // comment");
        assert!(result.contains(COMMENT));
        assert!(result.contains("comment"));
    }

    #[test]
    fn python_keywords_highlighted() {
        let result = highlight_line("python", "def foo(): return None");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("def"));
        assert!(result.contains("return"));
        assert!(result.contains("None"));
    }

    #[test]
    fn python_string_green() {
        let result = highlight_line("python", "s = 'hello'");
        assert!(result.contains(STRING));
        assert!(result.contains("hello"));
    }

    #[test]
    fn js_keywords_highlighted() {
        let result = highlight_line("javascript", "const x = 1; if (x) { return; }");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("const"));
        assert!(result.contains("if"));
        assert!(result.contains("return"));
    }

    #[test]
    fn js_template_string() {
        let result = highlight_line("js", "let s = `hello ${name}`;");
        assert!(result.contains(STRING));
        assert!(result.contains("hello"));
    }

    #[test]
    fn bash_keywords_highlighted() {
        let result = highlight_line("bash", "if [ -f file ]; then echo yes; fi");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("if"));
        assert!(result.contains("then"));
        assert!(result.contains("echo"));
        assert!(result.contains("fi"));
    }

    #[test]
    fn json_key_yellow() {
        let result = highlight_line("json", "{\"name\": \"Alice\"}");
        assert!(result.contains(KEY));
        assert!(result.contains("name"));
    }

    #[test]
    fn json_boolean_purple() {
        let result = highlight_line("json", "{\"active\": true}");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("true"));
    }

    #[test]
    fn json_null_purple() {
        let result = highlight_line("json", "{\"value\": null}");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("null"));
    }

    #[test]
    fn toml_key_yellow() {
        let result = highlight_line("toml", "name = \"Alice\"");
        assert!(result.contains(KEY));
        assert!(result.contains("name"));
    }

    #[test]
    fn toml_boolean_purple() {
        let result = highlight_line("toml", "active = true");
        assert!(result.contains(KEYWORD));
        assert!(result.contains("true"));
    }

    #[test]
    fn unknown_lang_passthrough() {
        assert_eq!(highlight_line("text", "hello"), "hello");
        assert_eq!(highlight_line("", "hello"), "hello");
        assert_eq!(highlight_line("brainfuck", "hello"), "hello");
    }

    #[test]
    fn rust_slash_in_string_not_comment() {
        let result = highlight_line("rust", "let url = \"http://example.com\";");
        assert!(result.contains(STRING));
        assert!(result.contains("http://example.com"));
        // One string span produces 2 parts when split
        let parts: Vec<&str> = result.split(STRING).collect();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn bash_hash_in_string_not_comment() {
        let result = highlight_line("bash", "echo \"price: $100\"");
        assert!(result.contains(STRING));
        assert!(result.contains("price: $100"));
    }
}
