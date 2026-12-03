use std::fs;
use std::path::Path;

use super::{match_score, CompletionCandidate, CompletionContext, CompletionKind};

const MAX_DEPTH: usize = 6;
const MAX_VISITED: usize = 2000;

fn is_ignored(name: &str, path: &str, patterns: &[String]) -> bool {
    for pattern in patterns {
        if pattern.ends_with('/') {
            let dir_name = pattern.trim_end_matches('/');
            if name == dir_name || path.starts_with(&format!("{}/", dir_name)) {
                return true;
            }
        } else if pattern.contains('*') {
            let parts: Vec<&str> = pattern.split('*').collect();
            if parts.len() == 2 {
                let prefix = parts[0];
                let suffix = parts[1];
                if name.starts_with(prefix) && name.ends_with(suffix) {
                    return true;
                }
            }
        } else if name == pattern || path.starts_with(&format!("{}/", pattern)) {
            return true;
        }
    }
    false
}

fn load_gitignore(root: &Path) -> Vec<String> {
    let gitignore_path = root.join(".gitignore");
    if !gitignore_path.exists() {
        return vec![];
    }
    match fs::read_to_string(&gitignore_path) {
        Ok(content) => content
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect(),
        Err(_) => vec![],
    }
}

fn is_hardcoded_ignored(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".next"
            | "dist"
            | "build"
    )
}

fn is_path_traversal(raw_query: &str) -> bool {
    if raw_query.contains('\0') {
        return true;
    }
    if raw_query.starts_with('/') || raw_query.starts_with('\\') {
        return true;
    }
    if raw_query == ".." {
        return true;
    }
    for segment in raw_query.split(['/', '\\']) {
        if segment == ".." {
            return true;
        }
    }
    if raw_query.len() >= 2 {
        let first = raw_query.chars().next().unwrap();
        if first.is_ascii_alphabetic() && raw_query.as_bytes()[1] == b':' {
            return true;
        }
    }
    false
}

pub(super) fn complete_at_path(
    before: &str,
    cursor: usize,
    ctx: &CompletionContext,
    max_results: usize,
) -> Option<Vec<CompletionCandidate>> {
    let chars: Vec<char> = before.chars().collect();
    if cursor > chars.len() {
        return None;
    }

    let mut token_start = cursor;
    while token_start > 0 && !chars[token_start - 1].is_whitespace() {
        token_start -= 1;
    }

    let token: String = chars[token_start..cursor].iter().collect();
    if !token.starts_with('@') {
        return None;
    }

    let raw_query = &token[1..];

    if is_path_traversal(raw_query) {
        return Some(vec![]);
    }

    let canonical_root = match ctx.workspace_root {
        Some(ref root) => match fs::canonicalize(root) {
            Ok(c) => c,
            Err(_) => return Some(vec![]),
        },
        None => return Some(vec![]),
    };

    let patterns = load_gitignore(&canonical_root);

    let mut seen = std::collections::HashSet::new();
    seen.insert(canonical_root.clone());
    let mut queue = vec![(canonical_root.clone(), 0)];
    let mut visited = 0;
    let mut candidates = vec![];

    while let Some((path, depth)) = queue.pop() {
        if visited >= MAX_VISITED {
            break;
        }
        visited += 1;

        if depth > 0 {
            let rel = match path.strip_prefix(&canonical_root) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let is_dir = path.is_dir();
            let display_path = if is_dir {
                format!("{}/", rel_str)
            } else {
                rel_str.clone()
            };

            if is_hardcoded_ignored(path.file_name().and_then(|n| n.to_str()).unwrap_or("")) {
                continue;
            }

            if is_ignored(
                path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                &rel_str,
                &patterns,
            ) {
                continue;
            }

            let score = if raw_query.is_empty() {
                Some(0)
            } else {
                match_score(raw_query, &display_path)
            };

            if let Some(s) = score {
                candidates.push((s, is_dir, display_path.clone(), path.clone(), display_path));
            }
        }

        if depth < MAX_DEPTH {
            if let Ok(entries) = fs::read_dir(&path) {
                for entry in entries.flatten() {
                    let entry_path = entry.path();
                    if let Ok(canonical_entry) = fs::canonicalize(&entry_path) {
                        if canonical_entry.starts_with(&canonical_root)
                            && seen.insert(canonical_entry.clone())
                        {
                            queue.push((canonical_entry, depth + 1));
                        }
                    }
                }
            }
        }
    }

    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| {
                if a.1 != b.1 {
                    if a.1 {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                } else {
                    a.2.len().cmp(&b.2.len())
                }
            })
            .then_with(|| a.2.cmp(&b.2))
    });

    let results: Vec<CompletionCandidate> = candidates
        .into_iter()
        .take(max_results)
        .map(|(score, is_dir, _rel_path, _path, display_path)| {
            let _ = score;
            CompletionCandidate {
                value: format!("@{}", display_path),
                label: display_path,
                description: if is_dir {
                    "Directory".into()
                } else {
                    "Workspace file".into()
                },
                kind: if is_dir {
                    CompletionKind::Directory
                } else {
                    CompletionKind::File
                },
                replace_start: token_start,
                replace_end: cursor,
            }
        })
        .collect();

    Some(results)
}
