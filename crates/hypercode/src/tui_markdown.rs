//! Clean terminal Markdown rendering with Mermaid diagram indicators and LaTeX math.

pub fn format_latex_for_terminal(expr: &str) -> String {
    unicodeit::replace(expr).trim().to_string()
}

pub fn render_display_math_for_terminal(expr: &str) -> String {
    if expr.trim().is_empty() {
        return String::new();
    }
    match std::panic::catch_unwind(|| term_maths::render(expr).to_string()) {
        Ok(rendered) if !rendered.trim().is_empty() => rendered.trim_end_matches('\n').to_string(),
        _ => format_latex_for_terminal(expr),
    }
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
                if !(expr.is_empty()
                    || expr.ends_with(' ')
                    || (chars[i + 1].is_ascii_digit()
                        && !expr.contains('\\')
                        && !expr.contains('^')
                        && !expr.contains('_')
                        && !expr.contains('=')))
                {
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
    if haystack.len() < needle.len() {
        return None;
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
                let source = code_lines.join("\n");
                match render_mermaid_compact(&source, width.max(40) as usize, &kind) {
                    Ok(diagram) if !diagram.trim().is_empty() => {
                        output.push_str(&format!("\x1b[1;35m┌─ ◈ Mermaid ({}) ──\x1b[0m\n", kind));
                        for dl in diagram.lines() {
                            output.push_str(&format!("\x1b[35m│\x1b[0m  {}\n", dl));
                        }
                        output.push_str("\x1b[90m└────────\x1b[0m\n");
                    }
                    _ => {
                        output.push_str(&format!(
                            "\x1b[1;35m┌─ ◈ Mermaid Diagram ({}) ──\x1b[0m\n",
                            kind
                        ));
                        for cl in &code_lines {
                            output.push_str(&format!("\x1b[35m│\x1b[0m  {}\n", cl));
                        }
                        output.push_str(
                            "\x1b[90m└─ (Interactive SVG diagram available in WebUI)\x1b[0m\n",
                        );
                    }
                }
            } else {
                let badge = if lang.is_empty() { "text" } else { lang };
                output.push_str(&format!("\x1b[1;36m┌─ {} ──\x1b[0m\n", badge));
                let highlighted = crate::tui_syntax::highlight_block(lang, &code_lines.join("\n"));
                for hl in &highlighted {
                    // Clip long code lines to fit terminal width (preformatted, no wrap)
                    let clipped = crate::tui::clip_ansi_to_width(hl, (width - 2).into());
                    output.push_str(&format!("│ {}\n", clipped));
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
            let rendered = render_display_math_for_terminal(&expr);
            for line in rendered.lines() {
                output.push_str(&format!("\x1b[36m  {}\x1b[0m\n", line));
            }
            // Only advance for single-line case; multi-line already advanced past closing $$
            if trimmed.ends_with("$$") && trimmed.len() > 4 {
                i += 1;
            }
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

fn display_width_of(s: &str) -> usize {
    s.chars().map(crate::tui::char_display_width).sum()
}

fn pad_to_display_width(s: &str, width: usize) -> String {
    let w = display_width_of(s);
    if w >= width {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(width - w))
    }
}

/// Render a Mermaid diagram compactly: tight gaps for layered layouts, and
/// tall top-down flowcharts transposed to LR when that is both shorter and
/// fits the width budget (a 4-node TD flowchart is otherwise ~34 lines).
fn render_mermaid_compact(
    source: &str,
    width: usize,
    kind: &str,
) -> Result<String, mermaid_text::Error> {
    let opts = mermaid_text::RenderOptions {
        max_width: Some(width),
        // Over-budget diagrams (ER/sequence minimum layouts) error out and
        // the caller falls back to the full source box instead of a
        // hard-clipped diagram.
        max_width_strict: true,
        gaps_override: Some((1, 1)),
        ..Default::default()
    };
    let diagram = mermaid_text::render_with_options(source, &opts)?;
    if kind != "flowchart" || diagram.lines().count() <= 16 {
        return Ok(diagram);
    }
    let Some(lr_source) = transpose_td_to_lr(source) else {
        return Ok(diagram);
    };
    let Ok(lr) = mermaid_text::render_with_width(&lr_source, Some(width)) else {
        return Ok(diagram);
    };
    let lr_lines = lr.lines().count();
    let lr_width = lr.lines().map(display_width_of).max().unwrap_or(0);
    if lr_lines < diagram.lines().count() && lr_width <= width {
        Ok(lr)
    } else {
        Ok(diagram)
    }
}

/// Rewrite a `graph TD`/`flowchart TB` directive to LR (first directive line
/// only). Returns None when the source declares no TD/TB direction.
fn transpose_td_to_lr(source: &str) -> Option<String> {
    let mut lines: Vec<String> = source.lines().map(|l| l.to_string()).collect();
    for line in lines.iter_mut() {
        let indent_len = line.len() - line.trim_start().len();
        let trimmed = line[indent_len..].to_string();
        for kw in ["graph", "flowchart"] {
            let Some(rest) = trimmed.strip_prefix(kw) else {
                continue;
            };
            if !rest.starts_with(|c: char| c.is_whitespace()) {
                continue;
            }
            let rest_trim = rest.trim_start();
            let dir_end = rest_trim
                .find(|c: char| c.is_whitespace())
                .unwrap_or(rest_trim.len());
            let token = &rest_trim[..dir_end];
            let core = token.trim_end_matches(';');
            if core == "TD" || core == "TB" {
                let suffix = &token[core.len()..];
                *line = format!(
                    "{}{}{}LR{}{}",
                    &line[..indent_len],
                    kw,
                    &rest[..rest.len() - rest_trim.len()],
                    suffix,
                    &rest_trim[dir_end..]
                );
                return Some(lines.join("\n"));
            }
        }
    }
    None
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
    // Compute display widths from header and data rows only (skip GFM
    // separator row at index 1). Display width (not byte/char count) so
    // emoji/wide cells pad correctly.
    for row in std::iter::once(&rows[0]).chain(rows.iter().skip(2)) {
        for (j, cell) in row.iter().enumerate() {
            if j < num_cols {
                col_widths[j] = col_widths[j].max(display_width_of(cell));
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
            "\x1b[1m{}\x1b[0m",
            pad_to_display_width(cell, col_widths[j])
        ));
    }
    header_row.push_str(" │");
    output.push_str(&header_row);
    output.push('\n');
    // Separator segments span each column's padded inner width (content
    // width + the single space of padding on each side).
    let mut sep = String::from("├");
    for (j, w) in col_widths.iter().enumerate() {
        if j > 0 {
            sep.push('┼');
        }
        sep.push_str(&"─".repeat(w + 2));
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
                row_str.push_str(&pad_to_display_width(cell, col_widths[j]));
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
        // unicodeit converts subscripts to Unicode subscript characters
        assert_eq!(
            format_latex_for_terminal("\\sum_{i=1}^{\\infty}"),
            "∑ᵢ₌₁^{∞}"
        );
        assert_eq!(format_latex_for_terminal("a \\leq b"), "a ≤ b");
        assert_eq!(format_latex_for_terminal("f: A \\rightarrow B"), "f: A → B");
    }

    #[test]
    fn test_render_display_math_for_terminal() {
        // term-maths renders fractions as multi-line 2D Unicode
        let rendered = render_display_math_for_terminal("\\frac{a}{b}");
        assert!(!rendered.is_empty());
        assert!(rendered.contains('a'));
        assert!(rendered.contains('b'));
        // Should contain a horizontal line (fraction bar)
        assert!(rendered.contains('─') || rendered.contains('-'));
        // Must be multi-line 2D output
        assert!(rendered.lines().count() >= 2);

        // Sum with limits
        let rendered = render_display_math_for_terminal("\\sum_{i=1}^{n} i");
        assert!(!rendered.is_empty());
        assert!(rendered.contains('∑'));

        // Fallback on incomplete LaTeX
        let rendered = render_display_math_for_terminal("\\frac{a}{");
        assert!(!rendered.is_empty());
        // Should fall back to unicodeit output
        assert!(rendered.contains("a"));
    }

    #[test]
    fn test_inline_latex_with_currency_protection() {
        // Inline LaTeX should work
        let rendered = format_inline_markdown("Energy: $E = mc^2$");
        assert!(rendered.contains("E = mc²"));

        // Greek letters
        let rendered = format_inline_markdown("$\\alpha + \\beta \\leq \\gamma$");
        assert!(rendered.contains("α + β ≤ γ"));

        // Currency should NOT be treated as math
        let rendered = format_inline_markdown("Price: $100");
        assert!(rendered.contains("$100"));

        let rendered = format_inline_markdown("Cost: $50");
        assert!(rendered.contains("$50"));

        // Multiple prices on same line
        let rendered = format_inline_markdown("Price: $100 and $50");
        assert!(rendered.contains("$100"));
        assert!(rendered.contains("$50"));

        // Price range
        let rendered = format_inline_markdown("Range: $100-$50");
        assert!(rendered.contains("$100"));
        assert!(rendered.contains("$50"));

        // But math with digits should still work
        let rendered = format_inline_markdown("$2x^2 = 8$");
        assert!(rendered.contains("2x² = 8"));

        let rendered = format_inline_markdown("$1 + 2 = 3$");
        assert!(rendered.contains("1 + 2 = 3"));

        let rendered = format_inline_markdown("$2\\pi$");
        assert!(rendered.contains("2π"));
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
        // Comment line is highlighted by syntect (check for comment text with ANSI)
        let plain = strip_ansi(&rendered);
        assert!(plain.contains("# comment"));
        // Verify the comment line has ANSI highlighting (not plain text)
        // The comment is split into separate ANSI spans (# and comment), so check for parts
        let lines: Vec<&str> = rendered.lines().collect();
        let comment_line = lines
            .iter()
            .find(|l| l.contains("#") && l.contains("comment"));
        assert!(
            comment_line.is_some(),
            "rendered output should contain comment line. Plain:\n{}",
            plain
        );
        let comment_line = comment_line.unwrap();
        assert!(
            comment_line.contains('\x1b'),
            "comment should be highlighted: {:?}",
            comment_line
        );
        // Mermaid should now render as actual diagram
        assert!(rendered.contains("\x1b[1;35m┌─ ◈ Mermaid (flowchart) ──\x1b[0m"));
        assert!(rendered.contains("A"));
        assert!(rendered.contains("B"));
        assert!(rendered.contains("├───┼───┤"));
        assert!(rendered.contains("\x1b[1mA\x1b[0m"));
        assert!(rendered.contains("│ 1 │ 2 │"));
        // Display math should render via term-maths
        assert!(rendered.contains("E = mc²"));
    }

    #[test]
    fn test_mermaid_rendering() {
        let md = "```mermaid\nflowchart LR\n A[Start] --> B[End]\n```";
        let rendered = render_markdown_for_terminal(md, 80);
        // Should render as actual diagram with box-drawing characters
        assert!(rendered.contains("\x1b[1;35m┌─ ◈ Mermaid (flowchart) ──\x1b[0m"));
        assert!(rendered.contains("Start"));
        assert!(rendered.contains("End"));
        // Check for box/arrow characters inside the diagram body (not just outer border)
        // Strip the │ prefix from each line and check inner content
        let inner_lines: Vec<&str> = rendered
            .lines()
            .filter(|l| l.contains("│"))
            .map(|l| l.split("│").nth(1).unwrap_or(""))
            .collect();
        let inner = inner_lines.join("\n");
        let has_inner_box_chars = inner.contains('┌')
            || inner.contains('┐')
            || inner.contains('└')
            || inner.contains('┘')
            || inner.contains('▶')
            || inner.contains('→')
            || inner.contains('>')
            || inner.contains('─');
        assert!(
            has_inner_box_chars,
            "Diagram body should contain box/arrow characters"
        );
    }

    #[test]
    fn test_mermaid_fallback_on_invalid() {
        let md = "```mermaid\nnot valid mermaid syntax at all\n```";
        let rendered = render_markdown_for_terminal(md, 80);
        // Should fall back to showing raw source
        assert!(rendered.contains("\x1b[1;35m┌─ ◈ Mermaid Diagram (diagram) ──\x1b[0m"));
        assert!(rendered.contains("not valid mermaid syntax at all"));
    }

    #[test]
    fn test_mermaid_fallback_shows_full_source() {
        // `kanban` is a real Mermaid kind that mermaid-text 0.58 rejects
        // with UnsupportedDiagram (verified against the crate: gantt and
        // erDiagram both render Ok in 0.58, kanban errors), so this
        // exercises the fallback branch. >8 lines, several indented.
        let source_lines = [
            "kanban",
            "    Todo",
            "      Task 1",
            "      Task 2",
            "      Task 3",
            "      Task 4",
            "    Doing",
            "      Task 5",
            "      Task 6",
            "      Task 7",
            "    Done",
            "      Task 8",
        ];
        let md = format!("```mermaid\n{}\n```", source_lines.join("\n"));
        let rendered = render_markdown_for_terminal(&md, 80);
        assert!(rendered.contains("\x1b[1;35m┌─ ◈ Mermaid Diagram (diagram) ──\x1b[0m"));
        for line in &source_lines {
            assert!(
                rendered.contains(&format!("\x1b[35m│\x1b[0m  {}", line)),
                "fallback should contain source line verbatim (indentation intact): {line:?}\n--- rendered ---\n{rendered}"
            );
        }
        assert!(
            !rendered.contains("\x1b[35m│\x1b[0m  ...\n"),
            "fallback must not contain the truncation marker line\n--- rendered ---\n{rendered}"
        );
        assert!(rendered.contains("\x1b[90m└─ (Interactive SVG diagram available in WebUI)\x1b[0m"));
    }

    #[test]
    fn test_display_math_multiline_no_skip() {
        // Test actual multi-line display math block (not single-line $$...$$)
        let md = "$$\n\\frac{a}{b}\n$$\nThis line should appear\n$$x^2$$";
        let rendered = render_markdown_for_terminal(md, 80);
        assert!(rendered.contains("This line should appear"));
        assert!(rendered.contains("x²"));
    }

    #[test]
    fn test_bold_short_strings_no_panic() {
        // Regression: bold markup with fewer than 2 chars after ** used to panic
        // due to underflow in find_chars.
        let rendered = format_inline_markdown("**x");
        assert!(rendered.contains("**x"));
        let rendered = format_inline_markdown("**");
        assert!(rendered.contains("**"));
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for nc in chars.by_ref() {
                    if nc.is_ascii_alphabetic() || nc == '~' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn test_table_separator_matches_column_widths() {
        // Regression: separator hardcoded 3-dash segments; emoji cells must
        // be measured by display width so every row has the same width.
        let table = "| Feature | Status | Notes |\n|---|---|---|\n| Markdown Tables | ✅ Working | This is the test |\n| Code Blocks | ✅ Working | ```rust let x = 42; ``` |";
        let out = render_markdown_for_terminal(table, 76);
        let lines: Vec<String> = out.lines().map(strip_ansi).collect();
        // Column display widths: Feature→"Markdown Tables"=15, Status→"✅ Working"=10 (✅ is wide), Notes→23.
        let expected_sep = format!("├{}┼{}┼{}┤", "─".repeat(17), "─".repeat(12), "─".repeat(25));
        assert!(
            lines.iter().any(|l| l == &expected_sep),
            "separator mismatch:\n{}",
            lines.join("\n")
        );
        let widths: Vec<usize> = lines
            .iter()
            .map(|l| l.chars().map(crate::tui::char_display_width).sum())
            .collect();
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "all table lines must share one display width: {widths:?}\n{}",
            lines.join("\n")
        );
    }

    #[test]
    fn test_mermaid_td_transposes_to_lr_when_tall() {
        // Regression: TD flowcharts rendered 34 lines for 4 nodes, eating the
        // screen. Tall TD diagrams should transpose to LR when it fits.
        let mermaid = "```mermaid\ngraph TD\n    A[Start] --> B{Decision}\n    B -->|Yes| C[Process]\n    B -->|No| D[End]\n    C --> D\n```";
        let out = strip_ansi(&render_markdown_for_terminal(mermaid, 96));
        let line_count = out.lines().count();
        assert!(
            line_count <= 12,
            "TD diagram must render compactly (LR transpose), got {line_count} lines:\n{out}"
        );
        assert!(out.contains("Start"), "{out}");
        assert!(out.contains("End"), "{out}");
    }

    #[test]
    fn test_mermaid_er_respects_width_budget() {
        // Regression: primary render lost the width hint, so wide diagrams
        // were hard-clipped at the frame instead of laid out for the width.
        let mermaid = "```mermaid\nerDiagram\n    CUSTOMER ||--o{ ORDER : places\n    ORDER ||--|{ ITEM : contains\n```";
        let out = strip_ansi(&render_markdown_for_terminal(mermaid, 48));
        let max_w = out
            .lines()
            .map(|l| l.chars().map(crate::tui::char_display_width).sum::<usize>())
            .max()
            .unwrap_or(0);
        assert!(
            max_w <= 48,
            "ER diagram must lay out within the width budget, got {max_w}:\n{out}"
        );
    }

    #[test]
    fn test_mermaid_sequence_still_renders() {
        let mermaid =
            "```mermaid\nsequenceDiagram\n    Alice->>Bob: Hello\n    Bob-->>Alice: Hi\n```";
        let out = strip_ansi(&render_markdown_for_terminal(mermaid, 96));
        assert!(out.contains("Mermaid (sequence)"), "{out}");
        assert!(out.contains("Alice"), "{out}");
        assert!(out.contains("Bob"), "{out}");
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

    #[test]
    fn test_fenced_rust_block_has_syntax_highlighting() {
        let md = "```rust\nlet x = 42;\n```";
        let rendered = render_markdown_for_terminal(md, 80);
        assert!(rendered.contains("\x1b[1;36m┌─ rust ──\x1b[0m"));
        // Should contain ANSI color codes from syntect (24-bit or 8-bit)
        assert!(
            rendered.contains("\x1b[38;2;") || rendered.contains("\x1b[3"),
            "fenced rust block should have syntax highlighting"
        );
        // Strip ANSI to check content
        let plain = strip_ansi(&rendered);
        assert!(plain.contains("let x = 42;"));
    }

    #[test]
    fn test_fenced_unknown_lang_passthrough() {
        let md = "```brainfuck\nhello world\n```";
        let rendered = render_markdown_for_terminal(md, 80);
        assert!(rendered.contains("\x1b[1;36m┌─ brainfuck ──\x1b[0m"));
        // Unknown lang should pass through without ANSI codes on the content
        let lines: Vec<&str> = rendered.lines().collect();
        let content_line = lines.iter().find(|l| l.contains("hello world")).unwrap();
        assert!(
            !content_line.contains("\x1b[38;2;"),
            "unknown lang should not be highlighted"
        );
    }

    #[test]
    fn test_fenced_long_line_clips_without_panic() {
        let long_code = "let x = ".to_owned() + &"a".repeat(200);
        let md = format!("```rust\n{}\n```", long_code);
        let rendered = render_markdown_for_terminal(&md, 40);
        // Should not panic and should clip
        let plain = strip_ansi(&rendered);
        assert!(plain.contains("let x = "));
        // Line should be clipped to fit width (not wrapped)
        let lines: Vec<&str> = plain.lines().collect();
        let code_line = lines.iter().find(|l| l.contains("let x = ")).unwrap();
        let display_width = code_line
            .chars()
            .map(crate::tui::char_display_width)
            .sum::<usize>();
        assert!(
            display_width <= 40,
            "code line should be clipped to fit width, got {}",
            display_width
        );
    }
}
