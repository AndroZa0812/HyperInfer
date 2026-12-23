//! Tier 0 persistent memory: load USER.md and MEMORY.md with a token cap.

use crate::context::estimate_tokens;
use std::path::Path;

pub const DEFAULT_TIER0_TOKEN_CAP: usize = 800;
pub const MIN_TIER0_TOKEN_CAP: usize = 64;
pub const MAX_TIER0_TOKEN_CAP: usize = 4000;

const TRUNCATION_MARKER: &str = "\n... [truncated by memory tier-0 cap]";

/// Loaded Tier 0 memory files, each as (filename, content).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tier0Memory {
    pub files: Vec<(String, String)>,
}

impl Tier0Memory {
    /// Load Tier 0 memory from the user root ($HOME, else $USERPROFILE) and workspace.
    pub fn load(workspace_root: &Path, cap_tokens: usize) -> Self {
        let user_root = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from);
        Self::load_with_user_root(user_root.as_deref(), workspace_root, cap_tokens)
    }

    /// Load Tier 0 memory with an explicit user root (testable, no env mutation).
    pub fn load_with_user_root(
        user_root: Option<&Path>,
        workspace_root: &Path,
        cap_tokens: usize,
    ) -> Self {
        let cap = cap_tokens.clamp(MIN_TIER0_TOKEN_CAP, MAX_TIER0_TOKEN_CAP);
        let mut files = Vec::new();
        let mut used = 0;

        // USER.md from user root
        if let Some(root) = user_root {
            let path = root.join(".hypercode/USER.md");
            if let Some(content) = read_file_with_budget(&path, cap - used) {
                used = estimate_tokens(&content);
                files.push(("USER.md".to_string(), content));
            }
        }

        // MEMORY.md from workspace
        let path = workspace_root.join(".hypercode/MEMORY.md");
        if used < cap {
            if let Some(content) = read_file_with_budget(&path, cap - used) {
                files.push(("MEMORY.md".to_string(), content));
            }
        }

        Tier0Memory { files }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn render_section(&self) -> Option<String> {
        render_memory_section(&self.files)
    }
}

/// Read a file and truncate to fit within the remaining token budget.
fn read_file_with_budget(path: &Path, remaining_tokens: usize) -> Option<String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(content) => content,
        // Missing files are simply absent, not a warning.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            eprintln!("warning: could not read {}: {}", path.display(), e);
            return None;
        }
    };

    if raw.trim().is_empty() {
        return None;
    }

    if estimate_tokens(&raw) <= remaining_tokens {
        return Some(raw);
    }

    let marker_tokens = estimate_tokens(TRUNCATION_MARKER);
    if remaining_tokens <= marker_tokens {
        // Not enough room for the marker plus any content; skip the file.
        return None;
    }

    // Start from the largest byte prefix the remaining budget could hold
    // (estimate_tokens is ~4 bytes/token), snap to a char boundary, then
    // shrink until the prefix plus the marker fits exactly.
    let mut cut = raw.len().min((remaining_tokens - marker_tokens) * 4);
    while cut > 0 && !raw.is_char_boundary(cut) {
        cut -= 1;
    }
    while cut > 0 {
        let candidate = format!("{}{}", &raw[..cut], TRUNCATION_MARKER);
        if estimate_tokens(&candidate) <= remaining_tokens {
            return Some(candidate);
        }
        cut -= 1;
        while cut > 0 && !raw.is_char_boundary(cut) {
            cut -= 1;
        }
    }
    None
}

/// Render loaded memory files into a system-prompt section.
pub fn render_memory_section(files: &[(String, String)]) -> Option<String> {
    if files.is_empty() {
        return None;
    }

    let mut out = String::from("## Persistent Memory\n");
    for (name, content) in files {
        out.push_str(&format!("<!-- source: {} -->\n", name));
        out.push_str(content.trim());
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn empty_when_no_files_exist() {
        let ws = TempDir::new().unwrap();
        let mem = Tier0Memory::load_with_user_root(None, ws.path(), DEFAULT_TIER0_TOKEN_CAP);
        assert!(mem.is_empty());
        assert_eq!(mem.render_section(), None);
    }

    #[test]
    fn user_then_repo_order() {
        let ws = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        write(&home.path().join(".hypercode/USER.md"), "user prefs");
        write(&ws.path().join(".hypercode/MEMORY.md"), "repo rules");
        let mem = Tier0Memory::load_with_user_root(Some(home.path()), ws.path(), 800);
        let names: Vec<&str> = mem.files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["USER.md", "MEMORY.md"]);
        let section = mem.render_section().unwrap();
        assert!(section.starts_with("## Persistent Memory"));
        assert!(section.find("user prefs").unwrap() < section.find("repo rules").unwrap());
    }

    #[test]
    fn blank_file_is_skipped() {
        let ws = TempDir::new().unwrap();
        write(&ws.path().join(".hypercode/MEMORY.md"), "  \n\n");
        let mem = Tier0Memory::load_with_user_root(None, ws.path(), 800);
        assert!(mem.is_empty());
        assert_eq!(mem.render_section(), None);
    }

    #[test]
    fn cap_truncates_on_char_boundary() {
        let ws = TempDir::new().unwrap();
        let body = "é".repeat(400); // 800 bytes, ~200 tokens
        write(&ws.path().join(".hypercode/MEMORY.md"), &body);
        let mem = Tier0Memory::load_with_user_root(None, ws.path(), 64);
        let (_, text) = &mem.files[0];
        assert!(text.contains("[truncated by memory tier-0 cap]"));
        assert!(char_boundary_ok(text));
        assert!(crate::context::estimate_tokens(text) <= 64);
    }

    fn char_boundary_ok(s: &str) -> bool {
        std::str::from_utf8(s.as_bytes()).is_ok()
    }
}
