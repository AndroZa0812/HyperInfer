//! Clean terminal Markdown rendering with Mermaid diagram indicators and LaTeX math.

const LATEX_TOKENS: &[(&str, &str)] = &[
    ("\\alpha", "α"),
    ("\\beta", "β"),
    ("\\gamma", "γ"),
    ("\\delta", "δ"),
    ("\\theta", "θ"),
    ("\\lambda", "λ"),
    ("\\pi", "π"),
    ("\\sigma", "σ"),
    ("\\omega", "ω"),
    ("\\sum", "∑"),
    ("\\prod", "∏"),
    ("\\int", "∫"),
    ("\\sqrt", "√"),
    ("\\infty", "∞"),
    ("\\pm", "±"),
    ("\\times", "×"),
    ("\\div", "÷"),
    ("\\cdot", "·"),
    ("\\leq", "≤"),
    ("\\le", "≤"),
    ("\\geq", "≥"),
    ("\\ge", "≥"),
    ("\\neq", "≠"),
    ("\\ne", "≠"),
    ("\\approx", "≈"),
    ("\\rightarrow", "→"),
    ("\\to", "→"),
    ("\\leftarrow", "←"),
    ("\\Rightarrow", "⇒"),
    ("^2", "²"),
    ("^3", "³"),
    ("^n", "ⁿ"),
];

pub fn format_latex_for_terminal(expr: &str) -> String {
    let mut result = expr.to_string();
    for (token, replacement) in LATEX_TOKENS {
        result = result.replace(token, replacement);
    }
    result.trim().to_string()
}

pub fn format_inline_markdown(line: &str) -> String {
    let mut result = String::with_capacity(line.len() + 64);
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;
    while i < len {
        if chars[i] == '`' {
            if let Some(e) = chars[i + 1..].iter().position(|&c| c == '`') {
                let code: String = chars[i + 1..i + 1 + e].iter().collect();
                result.push_str("\x1b[33m");
                result.push_str(&code);
                result.push_str("\x1b[0m");
                i += 2 + e;
                continue;
            }
        }
        if chars[i] == '*' && i + 1 < len && chars[i + 1] == '*' {
            if let Some(e) = find_chars(&chars[i + 2..], &['*', '*']) {
                let bold: String = chars[i + 2..i + 2 + e].iter().collect();
                result.push_str("\x1b[1m");
                result.push_str(&bold);
                result.push_str("\x1b[0m");
                i += 4 + e;
                continue;
            }
        }
        if chars[i] == '*' && i + 1 < len && chars[i + 1] != '*' {
            if let Some(e) = chars[i + 1..].iter().position(|&c| c == '*') {
                let italic: String = chars[i + 1..i + 1 + e].iter().collect();
                result.push_str("\x1b[3m");
                result.push_str(&italic);
                result.push_str("\x1b[0m");
                i += 2 + e;
                continue;
            }
        }
        if chars[i] == '$' && i + 1 < len && !chars[i + 1].is_whitespace() {
            if let Some(e) = chars[i + 1..].iter().position(|&c| c == '$') {
                let expr: String = chars[i + 1..i + 1 + e].iter().collect();
                if !expr.is_empty() && !expr.ends_with(' ') {
                    result.push_str("\x1b[36m");
                    result.push_str(&format_latex_for_terminal(&expr));
                    result.push_str("\x1b[0m");
                    i += 2 + e;
                    continue;
                }
            }
        }
        result.push(chars[i]);
        i += 1;
    }
    result
}

fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    for i in 0..=haystack.len() - needle.len() {
        if haystack[i..i + needle.len()] == *needle {
            return Some(i);
        }
    }
    None
}

pub fn render_markdown_for_terminal(markdown: &str, width: u16) -> String {
    let mut output = String::new();
    let lines: Vec<&str> = markdown.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            let lang = trimmed.trim_start_matches('`').trim();
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            if lang.eq_ignore_ascii_case("mermaid") {
                let kind = detect_mermaid_kind(&code_lines);
                output.push_str(&format!(
                    "\x1b[1;35m┌─ ◈ Mermaid Diagram ({}) ──\x1b[0m\n",
                    kind
                ));
                for cl in code_lines.iter().take(8) {
                    output.push_str(&format!("\x1b[35m│\x1b[0m  {}\n", cl.trim()));
                }
                if code_lines.len() > 8 {
                    output.push_str("\x1b[35m│\x1b[0m  ...\n");
                }
                output.push_str("\x1b[90m└─ (Interactive SVG diagram available in WebUI)\x1b[0m\n");
            } else {
                let badge = if lang.is_empty() { "text" } else { lang };
                output.push_str(&format!("\x1b[1;36m┌─ {} ──\x1b[0m\n", badge));
                for cl in &code_lines {
                    let prefix = if cl.trim().starts_with("//") || cl.trim().starts_with('#') {
                        "\x1b[90m│\x1b[0m "
                    } else {
                        "│ "
                    };
                    output.push_str(&format!("{}{}\n", prefix, cl));
                }
                output.push_str("\x1b[90m└────────\x1b[0m\n");
            }
            continue;
        }
        if trimmed.starts_with("$$") {
            let expr = if trimmed.ends_with("$$") && trimmed.len() > 4 {
                trimmed[2..trimmed.len() - 2].trim().to_string()
            } else {
                let mut expr_lines = Vec::new();
                i += 1;
                while i < lines.len() && !lines[i].trim().starts_with("$$") {
                    expr_lines.push(lines[i]);
                    i += 1;
                }
                if i < lines.len() {
                    i += 1;
                }
                expr_lines.join("\n").trim().to_string()
            };
            output.push_str(&format!(
                "\x1b[36m  ⟨math⟩ \x1b[1m{}\x1b[0m\n",
                format_latex_for_terminal(&expr)
            ));
            i += 1;
            continue;
        }
        if trimmed.starts_with('|')
            && trimmed.ends_with('|')
            && i + 1 < lines.len()
            && lines[i + 1].contains("---")
            && lines[i + 1].contains('|')
        {
            let table_lines = collect_table_lines(&lines, i);
            render_table(&mut output, &table_lines, width);
            i += table_lines.len();
            continue;
        }
        if let Some(stripped) = trimmed.strip_prefix("### ") {
            output.push_str(&format!("\x1b[1;33m### {}\x1b[0m\n", stripped));
        } else if let Some(stripped) = trimmed.strip_prefix("## ") {
            output.push_str(&format!("\x1b[1;32m## {}\x1b[0m\n", stripped));
        } else if let Some(stripped) = trimmed.strip_prefix("# ") {
            output.push_str(&format!("\x1b[1;34m# {}\x1b[0m\n", stripped));
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            let indent = line.len() - line.trim_start().len();
            output.push_str(&format!(
                "{}\x1b[36m•\x1b[0m {}\n",
                " ".repeat(indent),
                format_inline_markdown(&trimmed[2..])
            ));
        } else {
            output.push_str(&format!("{}\n", format_inline_markdown(line)));
        }
        i += 1;
    }
    output
}

fn detect_mermaid_kind(lines: &[&str]) -> String {
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let first_word = trimmed.split_whitespace().next().unwrap_or("");
        match first_word {
            "graph" | "flowchart" => return "flowchart".to_string(),
            "sequenceDiagram" => return "sequence".to_string(),
            "classDiagram" => return "class".to_string(),
            "stateDiagram" => return "state".to_string(),
            "erDiagram" => return "ER".to_string(),
            "gantt" => return "gantt".to_string(),
            "pie" => return "pie".to_string(),
            "journey" => return "journey".to_string(),
            _ => return "diagram".to_string(),
        }
    }
    "diagram".to_string()
}

fn collect_table_lines<'a>(lines: &'a [&'a str], start: usize) -> Vec<&'a str> {
    let mut table = Vec::new();
    let mut i = start;
    while i < lines.len() && lines[i].trim().starts_with('|') {
        table.push(lines[i]);
        i += 1;
    }
    table
}

fn render_table(output: &mut String, lines: &[&str], width: u16) {
    if lines.is_empty() {
        return;
    }
    let rows: Vec<Vec<String>> = lines
        .iter()
        .map(|line| {
            line.trim()
                .trim_start_matches('|')
                .trim_end_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect()
        })
        .collect();
    let num_cols = rows[0].len();
    let mut col_widths = vec![0; num_cols];
    // Compute widths from header and data rows only (skip GFM separator row at index 1)
    for row in std::iter::once(&rows[0]).chain(rows.iter().skip(2)) {
        for (j, cell) in row.iter().enumerate() {
            if j < num_cols {
                col_widths[j] = col_widths[j].max(cell.len());
            }
        }
    }
    let max_width = width.max(20) as usize;
    let total = col_widths.iter().sum::<usize>() + num_cols * 3;
    if total > max_width {
        let scale = max_width as f64 / total as f64;
        for w in &mut col_widths {
            *w = (*w as f64 * scale) as usize;
        }
    }
    let header = &rows[0];
    let mut header_row = String::from("│ ");
    for (j, cell) in header.iter().enumerate() {
        if j > 0 {
            header_row.push_str(" │ ");
        }
        header_row.push_str(&format!(
            "\x1b[1m{:<width$}\x1b[0m",
            cell,
            width = col_widths[j]
        ));
    }
    header_row.push_str(" │");
    output.push_str(&header_row);
    output.push('\n');
    let mut sep = String::from("├───");
    for _ in 1..num_cols {
        sep.push_str("┼───");
    }
    sep.push('┤');
    output.push_str(&sep);
    output.push('\n');
    for row in rows.iter().skip(2) {
        let mut row_str = String::from("│ ");
        for (j, cell) in row.iter().enumerate() {
            if j > 0 {
                row_str.push_str(" │ ");
            }
            if j < num_cols {
                row_str.push_str(&format!("{:<width$}", cell, width = col_widths[j]));
            }
        }
        row_str.push_str(" │");
        output.push_str(&row_str);
        output.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_latex_for_terminal() {
        assert_eq!(format_latex_for_terminal("\\alpha + \\beta"), "α + β");
        assert_eq!(format_latex_for_terminal("x^2 + y^2"), "x² + y²");
        assert_eq!(
            format_latex_for_terminal("\\sum_{i=1}^{\\infty}"),
            "∑_{i=1}^{∞}"
        );
        assert_eq!(format_latex_for_terminal("a \\leq b"), "a ≤ b");
        assert_eq!(format_latex_for_terminal("f: A \\rightarrow B"), "f: A → B");
    }

    #[test]
    fn test_render_markdown_headings_inline_and_lists() {
        let md = "# Title\n## Sub\n### Subsub\n\n- item with `code`\n- **bold** and *italic*\n\nPrice: $100\nMath: $\\alpha + \\beta$";
        let rendered = render_markdown_for_terminal(md, 80);
        assert!(rendered.contains("\x1b[1;34m# Title\x1b[0m"));
        assert!(rendered.contains("\x1b[1;32m## Sub\x1b[0m"));
        assert!(rendered.contains("\x1b[1;33m### Subsub\x1b[0m"));
        assert!(rendered.contains("\x1b[36m•\x1b[0m"));
        assert!(rendered.contains("\x1b[33mcode\x1b[0m"));
        assert!(rendered.contains("\x1b[1mbold\x1b[0m"));
        assert!(rendered.contains("\x1b[3mitalic\x1b[0m"));
        assert!(rendered.contains("$100"));
        assert!(rendered.contains("\x1b[36mα + β\x1b[0m"));
    }

    #[test]
    fn test_render_markdown_code_mermaid_table_and_display_math() {
        let md = "```python\n# comment\nprint('hello')\n```\n\n```mermaid\ngraph TD\nA-->B\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n$$E = mc^2$$";
        let rendered = render_markdown_for_terminal(md, 80);
        assert!(rendered.contains("\x1b[1;36m┌─ python ──\x1b[0m"));
        assert!(rendered.contains("\x1b[90m│\x1b[0m # comment"));
        assert!(rendered.contains("\x1b[1;35m┌─ ◈ Mermaid Diagram (flowchart) ──\x1b[0m"));
        assert!(rendered.contains("Interactive SVG diagram available in WebUI"));
        assert!(rendered.contains("├───┼───┤"));
        assert!(rendered.contains("\x1b[1mA\x1b[0m"));
        assert!(rendered.contains("│ 1 │ 2 │"));
        assert!(rendered.contains("\x1b[36m  ⟨math⟩ \x1b[1mE = mc²\x1b[0m"));
    }

    #[test]
    fn test_format_inline_markdown_utf8() {
        let input = "Arrow → **bold** and `code` with $\\alpha$";
        let rendered = format_inline_markdown(input);
        assert!(rendered.contains("→"));
        assert!(rendered.contains("\x1b[1mbold\x1b[0m"));
        assert!(rendered.contains("\x1b[33mcode\x1b[0m"));
        assert!(rendered.contains("\x1b[36mα\x1b[0m"));
    }
}
