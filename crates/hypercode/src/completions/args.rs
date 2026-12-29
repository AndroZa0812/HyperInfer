use super::{match_score, CompletionCandidate, CompletionContext, CompletionKind};
use crate::commands::find_command;

struct Token {
    text: String,
    start: usize,
    #[allow(dead_code)]
    end: usize,
}

fn tokenize(before: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = before.chars().peekable();
    let mut pos = 0;

    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            pos += 1;
            continue;
        }
        let start = pos;
        let mut text = String::new();
        text.push(c);
        pos += 1;
        while let Some(&nc) = chars.peek() {
            if nc.is_whitespace() {
                break;
            }
            chars.next();
            text.push(nc);
            pos += 1;
        }
        tokens.push(Token {
            text,
            start,
            end: pos,
        });
    }
    tokens
}

fn arg_candidates(
    labels: &[&str],
    query: &str,
    kind: CompletionKind,
    replace_start: usize,
    replace_end: usize,
) -> Vec<CompletionCandidate> {
    labels
        .iter()
        .filter_map(|&label| match_score(query, label).map(|score| (score, label)))
        .map(|(score, label)| {
            let _ = score;
            CompletionCandidate {
                value: label.to_string(),
                label: label.to_string(),
                description: String::new(),
                kind: kind.clone(),
                replace_start,
                replace_end,
            }
        })
        .collect()
}

fn model_candidates(
    ctx: &CompletionContext,
    query: &str,
    replace_start: usize,
    replace_end: usize,
) -> Vec<CompletionCandidate> {
    let mut seen = std::collections::HashSet::new();
    let mut results = Vec::new();
    for model in &ctx.models {
        if seen.insert(model.clone()) {
            if let Some(score) = match_score(query, model) {
                let _ = score;
                results.push(CompletionCandidate {
                    value: model.clone(),
                    label: model.clone(),
                    description: "Model".into(),
                    kind: CompletionKind::Model,
                    replace_start,
                    replace_end,
                });
            }
        }
    }
    results
}

fn rank_and_truncate(
    mut candidates: Vec<CompletionCandidate>,
    query: &str,
    max_results: usize,
) -> Vec<CompletionCandidate> {
    let mut scored: Vec<_> = candidates
        .iter_mut()
        .filter_map(|c| match_score(query, &c.label).map(|s| (s, c)))
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, c)| c.clone())
        .collect()
}

fn resume_candidates(
    ctx: &CompletionContext,
    before: &str,
    full_input: &str,
    cmd_end_chars: usize,
    max_results: usize,
) -> Vec<CompletionCandidate> {
    if ctx.sessions.is_empty() {
        return vec![];
    }
    // Skip whitespace right after `/resume` to find the start of the query span.
    let mut replace_start = cmd_end_chars;
    for ch in before.chars().skip(cmd_end_chars) {
        if ch.is_whitespace() {
            replace_start += 1;
        } else {
            break;
        }
    }
    let replace_end = full_input.chars().count();
    let full_query: String = before.chars().skip(replace_start).collect();
    let trimmed_query = full_query.trim();

    if trimmed_query.is_empty() {
        return ctx
            .sessions
            .iter()
            .take(max_results)
            .map(|s| CompletionCandidate {
                value: s.id_prefix.clone(),
                label: s.title.clone(),
                description: s.meta.clone(),
                kind: CompletionKind::Argument,
                replace_start,
                replace_end,
            })
            .collect();
    }

    let keywords: Vec<String> = trimmed_query
        .split_whitespace()
        .map(|k| k.to_lowercase())
        .collect();
    let full_lower = trimmed_query.to_lowercase();

    let mut scored: Vec<(u8, usize, &super::SessionCompletion)> = Vec::new();
    for (idx, session) in ctx.sessions.iter().enumerate() {
        let title_lower = session.title.to_lowercase();
        let id_lower = session.id_prefix.to_lowercase();
        let meta_lower = session.meta.to_lowercase();

        let score = if id_lower.starts_with(&full_lower) || title_lower.starts_with(&full_lower) {
            Some(0)
        } else if title_lower.contains(&full_lower) {
            Some(1)
        } else if keywords
            .iter()
            .all(|kw| title_lower.contains(kw) || id_lower.contains(kw) || meta_lower.contains(kw))
        {
            Some(2)
        } else {
            match_score(trimmed_query, &session.title)
                .or_else(|| match_score(trimmed_query, &session.id_prefix))
                .map(|s| s.saturating_add(3))
        };

        if let Some(s) = score {
            scored.push((s, idx, session));
        }
    }

    // Best match score first; ties preserve newest-first session ordering.
    scored.sort_by_key(|(score, idx, _)| (*score, *idx));

    scored
        .into_iter()
        .take(max_results)
        .map(|(_, _, s)| CompletionCandidate {
            value: s.id_prefix.clone(),
            label: s.title.clone(),
            description: s.meta.clone(),
            kind: CompletionKind::Argument,
            replace_start,
            replace_end,
        })
        .collect()
}

pub(super) fn complete_slash_args(
    before: &str,
    full_input: &str,
    cursor: usize,
    ctx: &CompletionContext,
    max_results: usize,
) -> Vec<CompletionCandidate> {
    let tokens = tokenize(before);
    if tokens.is_empty() {
        return vec![];
    }

    let cmd_name = tokens[0].text.trim_start_matches('/');
    let cmd = match find_command(cmd_name) {
        Some(c) => c,
        None => return vec![],
    };

    if cmd.name == "resume" {
        return resume_candidates(ctx, before, full_input, tokens[0].end, max_results);
    }

    let (arg_idx, arg_query, replace_start, replace_end) = if before.ends_with(char::is_whitespace)
    {
        (tokens.len() - 1, "", cursor, cursor)
    } else if tokens.len() >= 2 {
        let last = &tokens[tokens.len() - 1];
        (tokens.len() - 2, last.text.as_str(), last.start, cursor)
    } else {
        return vec![];
    };

    let mut candidates = Vec::new();

    match cmd.name {
        "model" => {
            if arg_idx == 0 {
                let subcmds = ["list", "refresh", "editor", "compaction"];
                candidates = arg_candidates(
                    &subcmds,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
                candidates.extend(model_candidates(ctx, arg_query, replace_start, replace_end));
            } else if arg_idx == 1 {
                let prev = tokens.get(1).map(|t| &t.text);
                if prev.as_ref().map(|s| s.as_str()) == Some("editor")
                    || prev.as_ref().map(|s| s.as_str()) == Some("compaction")
                {
                    candidates = model_candidates(ctx, arg_query, replace_start, replace_end);
                    let extras = ["none", "clear"];
                    candidates.extend(arg_candidates(
                        &extras,
                        arg_query,
                        CompletionKind::Argument,
                        replace_start,
                        replace_end,
                    ));
                }
            }
        }
        "approval" => {
            if arg_idx == 0 {
                let modes = [
                    "auto",
                    "ask",
                    "smart",
                    "mutations",
                    "all",
                    "build",
                    "plan",
                    "chat",
                ];
                candidates = arg_candidates(
                    &modes,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
            }
        }
        "config" => {
            if arg_idx == 0 {
                let subcmds = ["list", "set", "unset", "path"];
                candidates = arg_candidates(
                    &subcmds,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
            } else if arg_idx == 1 {
                let prev = tokens.get(1).map(|t| &t.text);
                if prev.as_ref().map(|s| s.as_str()) == Some("set")
                    || prev.as_ref().map(|s| s.as_str()) == Some("unset")
                {
                    let keys = [
                        "default_model",
                        "editor_model",
                        "compaction_model",
                        "approval_mode",
                        "local_url",
                        "gateway_url",
                        "custom_base_url",
                        "openai_api_key",
                        "anthropic_api_key",
                        "gemini_api_key",
                        "antigravity_api_key",
                        "local_api_key",
                        "gateway_api_key",
                        "custom_api_key",
                    ];
                    candidates = arg_candidates(
                        &keys,
                        arg_query,
                        CompletionKind::Argument,
                        replace_start,
                        replace_end,
                    );
                }
            } else if arg_idx == 2 {
                let prev = tokens.get(1).map(|t| &t.text);
                let key = tokens.get(2).map(|t| &t.text);
                if prev.as_ref().map(|s| s.as_str()) == Some("set") {
                    if key.as_ref().map(|s| s.as_str()) == Some("approval_mode") {
                        let modes = [
                            "auto",
                            "ask",
                            "smart",
                            "mutations",
                            "all",
                            "build",
                            "plan",
                            "chat",
                        ];
                        candidates = arg_candidates(
                            &modes,
                            arg_query,
                            CompletionKind::Argument,
                            replace_start,
                            replace_end,
                        );
                    } else if key.as_ref().map(|s| s.as_str()) == Some("default_model")
                        || key.as_ref().map(|s| s.as_str()) == Some("editor_model")
                        || key.as_ref().map(|s| s.as_str()) == Some("compaction_model")
                    {
                        candidates = model_candidates(ctx, arg_query, replace_start, replace_end);
                    }
                }
            }
        }
        "mcp" => {
            if arg_idx == 0 {
                let subcmds = [
                    "list",
                    "add",
                    "remove",
                    "enable",
                    "disable",
                    "tools",
                    "status",
                    "reload",
                    "load",
                    "unload",
                    "inspect",
                    "catalog-mode",
                ];
                candidates = arg_candidates(
                    &subcmds,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
            } else if arg_idx == 1 {
                let prev = tokens.get(1).map(|t| &t.text);
                if matches!(
                    prev.as_ref().map(|s| s.as_str()),
                    Some("remove")
                        | Some("enable")
                        | Some("disable")
                        | Some("load")
                        | Some("unload")
                        | Some("reload")
                        | Some("inspect")
                ) {
                    for server in &ctx.mcp_servers {
                        if let Some(score) = match_score(arg_query, server) {
                            let _ = score;
                            candidates.push(CompletionCandidate {
                                value: server.clone(),
                                label: server.clone(),
                                description: "MCP server".into(),
                                kind: CompletionKind::Argument,
                                replace_start,
                                replace_end,
                            });
                        }
                    }
                }
            }
        }
        "rewind" | "undo" => {
            if arg_idx == 0 {
                let scopes = ["list", "files", "conversation", "both"];
                candidates = arg_candidates(
                    &scopes,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
            } else if arg_idx == 1 {
                let scopes = ["files", "conversation", "both"];
                candidates = arg_candidates(
                    &scopes,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
            }
        }
        "update" | "self-update" => {
            if arg_idx == 0 {
                let flags = ["--check", "--version", "--yes"];
                candidates = arg_candidates(
                    &flags,
                    arg_query,
                    CompletionKind::Argument,
                    replace_start,
                    replace_end,
                );
            }
        }
        "skills" | "docs" if arg_idx == 0 && !ctx.skills.is_empty() => {
            let skill_labels: Vec<&str> = ctx.skills.iter().map(|s| s.as_str()).collect();
            candidates = arg_candidates(
                &skill_labels,
                arg_query,
                CompletionKind::Argument,
                replace_start,
                replace_end,
            );
        }
        _ => {}
    }

    rank_and_truncate(candidates, arg_query, max_results)
}
