//! Slash-command and path autocompletion for the HyperCode REPL.

mod args;
mod paths;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The kind of completion candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionKind {
    Command,
    Argument,
    Model,
    File,
    Directory,
}

/// A single completion suggestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionCandidate {
    pub value: String,
    pub label: String,
    pub description: String,
    pub kind: CompletionKind,
    pub replace_start: usize,
    pub replace_end: usize,
}

/// Compact session entry for `/resume <title|keywords|id>` autocompletion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCompletion {
    pub id_prefix: String,
    pub title: String,
    pub meta: String,
}

/// Context needed to generate completions.
#[derive(Debug, Clone, Default)]
pub struct CompletionContext {
    pub workspace_root: Option<PathBuf>,
    pub models: Vec<String>,
    pub mcp_servers: Vec<String>,
    /// Skill names available to `/skills <name>` and `/docs <name>`.
    pub skills: Vec<String>,
    /// Saved sessions (newest first) available to `/resume <title|keywords|id>`.
    pub sessions: Vec<SessionCompletion>,
    pub max_results: usize,
}

/// Score how well `query` matches `target` (lower is better).
/// Returns `None` if there is no match.
pub(crate) fn match_score(query: &str, target: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    let query_lower = query.to_lowercase();
    let target_lower = target.to_lowercase();

    // Exact prefix match
    if target_lower.starts_with(&query_lower) {
        return Some(0);
    }

    // Segment prefix match (split on /, _, -, .)
    for segment in target_lower.split(['/', '_', '-', '.']) {
        if segment.starts_with(&query_lower) {
            return Some(1);
        }
    }

    // Substring match
    if target_lower.contains(&query_lower) {
        return Some(2);
    }

    // Fuzzy subsequence match
    let query_chars: Vec<char> = query_lower.chars().collect();
    let mut qi = 0;
    for tc in target_lower.chars() {
        if qi < query_chars.len() && tc == query_chars[qi] {
            qi += 1;
        }
    }
    if qi == query_chars.len() {
        return Some(3);
    }

    None
}

/// Generate completion candidates for the given input at the cursor position.
pub fn complete(
    input: &str,
    cursor_chars: usize,
    ctx: &CompletionContext,
) -> Vec<CompletionCandidate> {
    let cursor = cursor_chars.min(input.chars().count());
    let before: String = input.chars().take(cursor).collect();
    let max_results = if ctx.max_results == 0 {
        20
    } else {
        ctx.max_results
    };

    // Try path completion first (@-mentions)
    if let Some(list) = paths::complete_at_path(&before, cursor, ctx, max_results) {
        return list;
    }

    // Slash command completion
    let trimmed = before.trim_start();
    if let Some(query) = trimmed.strip_prefix('/') {
        // If there's whitespace after the slash, it's argument completion
        if trimmed.chars().any(char::is_whitespace) {
            return args::complete_slash_args(&before, input, cursor, ctx, max_results);
        }

        // Command name completion
        let leading_ws = before.chars().count() - trimmed.chars().count();

        let mut scored: Vec<(u8, &crate::commands::SlashCommandSpec)> = vec![];
        for spec in crate::commands::SLASH_COMMANDS {
            let name_score = match_score(query, spec.name);
            let alias_scores: Vec<u8> = spec
                .aliases
                .iter()
                .filter_map(|a| match_score(query, a))
                .collect();
            let best = name_score
                .into_iter()
                .chain(alias_scores)
                .min()
                .unwrap_or(u8::MAX);
            if best != u8::MAX {
                scored.push((best, spec));
            }
        }

        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(b.1.name)));

        // Command-name completion must be able to list the whole registry:
        // never cap below its size (the cap still applies to arg/path
        // completion, where long lists are expected).
        let limit = max_results.max(crate::commands::SLASH_COMMANDS.len());
        scored
            .into_iter()
            .take(limit)
            .map(|(_, spec)| {
                let value = if spec.usage.contains('[') {
                    format!("/{} ", spec.name)
                } else {
                    format!("/{}", spec.name)
                };
                CompletionCandidate {
                    value,
                    label: format!("/{}", spec.name),
                    description: spec.description.to_string(),
                    kind: CompletionKind::Command,
                    replace_start: leading_ws,
                    replace_end: cursor,
                }
            })
            .collect()
    } else {
        vec![]
    }
}

/// Apply a completion candidate to the input, returning the new input and cursor position.
pub fn apply_completion(input: &str, candidate: &CompletionCandidate) -> (String, usize) {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let start = candidate.replace_start.min(len);
    let end = candidate.replace_end.min(len).max(start);

    let mut result: String = chars[..start].iter().collect();
    result.push_str(&candidate.value);
    result.extend(chars[end..].iter());

    let new_cursor = start + candidate.value.chars().count();
    (result, new_cursor)
}
