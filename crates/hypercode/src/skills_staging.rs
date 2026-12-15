//! Skills staging operations: list, diff, approve, reject.
//!
//! This module provides the human-facing operations for the skills staging
//! gate. Skills written to `.hypercode/skills/` are staged in
//! `.hypercode/pending/skills/` and must be explicitly approved before
//! becoming live. All operations are project-scoped (workspace root).

use crate::conventions::parse_frontmatter;
use std::fs;
use std::path::{Path, PathBuf};

/// List all staged (pending) skills in the workspace.
///
/// Returns a list of skill IDs (filenames without .md extension).
pub fn list_staged_skills(workspace_root: &Path) -> Result<Vec<String>, String> {
    let pending_dir = workspace_root.join(".hypercode/pending/skills");

    if !pending_dir.exists() {
        return Ok(Vec::new());
    }

    let mut skills = Vec::new();
    for entry in
        fs::read_dir(&pending_dir).map_err(|e| format!("Failed to read pending dir: {}", e))?
    {
        let entry = entry.map_err(|e| format!("Failed to read entry: {}", e))?;
        let path = entry.path();

        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if let Some(id) = name.strip_suffix(".md") {
                    // Symlink guard for each staged file
                    if verify_path_in_workspace(
                        &path,
                        workspace_root,
                        &format!("staged skill '{}'", id),
                    )
                    .is_ok()
                    {
                        skills.push(id.to_string());
                    }
                }
            }
        }
    }

    skills.sort();
    Ok(skills)
}

/// Get the path to a staged skill file.
fn staged_skill_path(workspace_root: &Path, id: &str) -> Result<PathBuf, String> {
    validate_skill_id(id)?;
    Ok(workspace_root.join(format!(".hypercode/pending/skills/{}.md", id)))
}

/// Get the path to a live skill file.
fn live_skill_path(workspace_root: &Path, id: &str) -> Result<PathBuf, String> {
    validate_skill_id(id)?;
    Ok(workspace_root.join(format!(".hypercode/skills/{}.md", id)))
}

/// Validate a skill ID (no path traversal, no slashes).
fn validate_skill_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("Skill ID must not be empty".to_string());
    }
    if id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(format!(
            "Invalid skill ID '{}': path traversal not allowed",
            id
        ));
    }
    Ok(())
}

/// Shared symlink guard: verify a path resolves within the workspace root.
///
/// Returns Ok(()) if the path is safe, Err with a message if it escapes
/// the workspace via symlink or cannot be canonicalized.
fn verify_path_in_workspace(path: &Path, workspace_root: &Path, label: &str) -> Result<(), String> {
    // Canonicalize the root once so the containment check is portable
    // (macOS tmpdirs are not canonical until resolved).
    let canon_root =
        std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    // Ancestor walk: deepest EXISTING component governs — covers a
    // symlinked .hypercode or .hypercode/skills even when the final file
    // does not exist yet (approve/rename would follow the symlink).
    let deepest = path
        .ancestors()
        .find(|a| a.exists())
        .map(|a| a.to_path_buf());
    if let Some(existing) = deepest {
        match std::fs::canonicalize(&existing) {
            Ok(canon) => {
                if !canon.starts_with(&canon_root) {
                    return Err(format!(
                        "Path '{}' resolves outside workspace root via symlink",
                        label
                    ));
                }
            }
            Err(_) => {
                // Exists but canonicalize failed — fail closed
                return Err(format!("Path '{}' could not be canonicalized", label));
            }
        }
    }
    Ok(())
}

/// Compute a unified diff between a staged skill and its live version.
///
/// Returns the diff as a string. If no live version exists, shows the
/// staged content as all additions under a "(new skill)" header.
pub fn diff_staged_skill(workspace_root: &Path, id: &str) -> Result<String, String> {
    let staged_path = staged_skill_path(workspace_root, id)?;
    let live_path = live_skill_path(workspace_root, id)?;

    if !staged_path.exists() {
        let staged = list_staged_skills(workspace_root)?;
        let hint = if staged.is_empty() {
            " (no staged skills)".to_string()
        } else {
            format!(" (staged: {})", staged.join(", "))
        };
        return Err(format!("No staged skill found for '{}'{}", id, hint));
    }

    // Symlink guard
    verify_path_in_workspace(
        &staged_path,
        workspace_root,
        &format!("staged skill '{}'", id),
    )?;
    verify_path_in_workspace(&live_path, workspace_root, &format!("live skill '{}'", id))?;

    let staged_content = fs::read_to_string(&staged_path)
        .map_err(|e| format!("Failed to read staged skill '{}': {}", id, e))?;

    if !live_path.exists() {
        // New skill — show all as additions
        let mut diff = format!(
            "(new skill) --- /dev/null\n+++ .hypercode/pending/skills/{}.md\n",
            id
        );
        for line in staged_content.lines() {
            diff.push_str(&format!("+{}\n", line));
        }
        return Ok(diff);
    }

    let live_content = fs::read_to_string(&live_path)
        .map_err(|e| format!("Failed to read live skill '{}': {}", id, e))?;

    // If identical, report no changes
    if live_content == staged_content {
        return Ok("(no changes)".to_string());
    }

    // Compute unified diff
    unified_line_diff(
        &format!(".hypercode/skills/{}.md", id),
        &format!(".hypercode/pending/skills/{}.md", id),
        &live_content,
        &staged_content,
    )
}

/// Approve a staged skill, moving it to the live skills directory.
///
/// If a live version exists, it is backed up to `.bak` before being replaced.
pub fn approve_staged_skill(workspace_root: &Path, id: &str) -> Result<String, String> {
    let staged_path = staged_skill_path(workspace_root, id)?;
    let live_path = live_skill_path(workspace_root, id)?;

    if !staged_path.exists() {
        return Err(format!("No staged skill found for '{}'", id));
    }

    // Symlink guard
    verify_path_in_workspace(
        &staged_path,
        workspace_root,
        &format!("staged skill '{}'", id),
    )?;
    verify_path_in_workspace(&live_path, workspace_root, &format!("live skill '{}'", id))?;

    // Validate frontmatter before approving
    let content = fs::read_to_string(&staged_path)
        .map_err(|e| format!("Failed to read staged skill '{}': {}", id, e))?;
    let fm = parse_frontmatter(&content);
    match fm.fields.get("name") {
        None => {
            return Err(format!(
                "Staged skill '{}' missing required 'name' frontmatter field",
                id
            ));
        }
        Some(name) if name != id => {
            return Err(format!(
                "Staged skill '{}' frontmatter name '{}' does not match filename stem",
                id, name
            ));
        }
        _ => {}
    }

    // Ensure live skills directory exists
    if let Some(parent) = live_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create skills directory: {}", e))?;
    }

    // Backup existing live skill if it exists (Windows-safe: rename over
    // an existing destination fails there, so copy+remove on windows).
    let backup_path = live_path.with_extension("md.bak");
    let had_live = live_path.exists();
    if had_live {
        #[cfg(windows)]
        {
            fs::copy(&live_path, &backup_path)
                .map_err(|e| format!("Failed to backup existing skill: {}", e))?;
            fs::remove_file(&live_path)
                .map_err(|e| format!("Failed to remove live skill for rename: {}", e))?;
        }
        #[cfg(not(windows))]
        {
            fs::rename(&live_path, &backup_path)
                .map_err(|e| format!("Failed to backup existing skill: {}", e))?;
        }
    }

    // Move staged to live (atomic on unix; on windows the live slot is now free)
    if let Err(e) = fs::rename(&staged_path, &live_path) {
        // Rollback: restore the live file from its backup so a failed
        // rename never leaves the skill deleted (only its .bak behind).
        let _ = fs::rename(&backup_path, &live_path);
        return Err(format!("Failed to approve skill '{}': {}", id, e));
    }

    Ok(format!("Skill '{}' approved and moved to live.", id))
}

/// Reject a staged skill, removing it from the pending directory.
pub fn reject_staged_skill(workspace_root: &Path, id: &str) -> Result<String, String> {
    let staged_path = staged_skill_path(workspace_root, id)?;

    if !staged_path.exists() {
        return Err(format!("No staged skill found for '{}'", id));
    }

    // Symlink guard
    verify_path_in_workspace(
        &staged_path,
        workspace_root,
        &format!("staged skill '{}'", id),
    )?;

    fs::remove_file(&staged_path).map_err(|e| format!("Failed to reject skill '{}': {}", id, e))?;

    Ok(format!("Skill '{}' rejected and removed from staging.", id))
}

/// Compute a unified line diff between two strings.
///
/// Uses a simple LCS-based approach. Returns a unified diff format string.
/// Caps input at 2000 lines each to avoid O(n*m) blowup on huge files.
fn unified_line_diff(
    old_path: &str,
    new_path: &str,
    old_content: &str,
    new_content: &str,
) -> Result<String, String> {
    const MAX_LINES: usize = 2000;
    let mut old_lines: Vec<&str> = old_content.lines().collect();
    let mut new_lines: Vec<&str> = new_content.lines().collect();

    if old_lines.len() > MAX_LINES {
        old_lines.truncate(MAX_LINES);
    }
    if new_lines.len() > MAX_LINES {
        new_lines.truncate(MAX_LINES);
    }

    // Compute LCS table
    let m = old_lines.len();
    let n = new_lines.len();
    let mut lcs = vec![vec![0usize; n + 1]; m + 1];

    for i in 1..=m {
        for j in 1..=n {
            if old_lines[i - 1] == new_lines[j - 1] {
                lcs[i][j] = lcs[i - 1][j - 1] + 1;
            } else {
                lcs[i][j] = std::cmp::max(lcs[i - 1][j], lcs[i][j - 1]);
            }
        }
    }

    // Backtrack to find diff
    let mut result = Vec::new();
    let mut i = m;
    let mut j = n;

    while i > 0 || j > 0 {
        if i > 0 && j > 0 && old_lines[i - 1] == new_lines[j - 1] {
            result.push((' ', old_lines[i - 1]));
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || lcs[i][j - 1] >= lcs[i - 1][j]) {
            result.push(('+', new_lines[j - 1]));
            j -= 1;
        } else {
            result.push(('-', old_lines[i - 1]));
            i -= 1;
        }
    }

    result.reverse();

    // Format as unified diff
    let mut diff = format!("--- {}\n+++ {}\n", old_path, new_path);
    let mut in_hunk = false;
    let mut old_start = 0;
    let mut new_start = 0;
    let mut old_count = 0;
    let mut new_count = 0;
    let mut old_line_num = 1;
    let mut new_line_num = 1;

    for (op, line) in &result {
        match *op {
            ' ' => {
                if !in_hunk {
                    old_start = old_line_num;
                    new_start = new_line_num;
                    in_hunk = true;
                }
                old_count += 1;
                new_count += 1;
                diff.push_str(&format!(" {}\n", line));
                old_line_num += 1;
                new_line_num += 1;
            }
            '-' => {
                if !in_hunk {
                    old_start = old_line_num;
                    new_start = new_line_num;
                    in_hunk = true;
                }
                old_count += 1;
                diff.push_str(&format!("-{}\n", line));
                old_line_num += 1;
            }
            '+' => {
                if !in_hunk {
                    old_start = old_line_num;
                    new_start = new_line_num;
                    in_hunk = true;
                }
                new_count += 1;
                diff.push_str(&format!("+{}\n", line));
                new_line_num += 1;
            }
            _ => {}
        }
    }

    if in_hunk {
        // Insert hunk header after the +++ line
        let header = format!(
            "@@ -{},{} +{},{} @@\n",
            old_start, old_count, new_start, new_count
        );
        // Find the position after the +++ line (second newline)
        let first_newline = diff.find('\n').unwrap();
        let second_newline = diff[first_newline + 1..].find('\n').unwrap() + first_newline + 1;
        diff.insert_str(second_newline + 1, &header);
    }

    Ok(diff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup_test_workspace() -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        fs::create_dir_all(root.join(".hypercode/skills")).unwrap();
        fs::create_dir_all(root.join(".hypercode/pending/skills")).unwrap();
        (tmp, root)
    }

    #[test]
    fn test_list_staged_skills_empty() {
        let (_tmp, root) = setup_test_workspace();
        let skills = list_staged_skills(&root).unwrap();
        assert!(skills.is_empty());
    }

    #[test]
    fn test_list_staged_skills_missing_dir() {
        let tmp = TempDir::new().unwrap();
        // No .hypercode dir at all — empty, no error
        let skills = list_staged_skills(tmp.path()).unwrap();
        assert!(skills.is_empty());
    }

    #[test]
    fn test_list_staged_skills_with_files() {
        let (_tmp, root) = setup_test_workspace();
        let pending_dir = root.join(".hypercode/pending/skills");

        // Create some staged skills
        fs::write(pending_dir.join("foo.md"), "# Foo\n").unwrap();
        fs::write(pending_dir.join("bar.md"), "# Bar\n").unwrap();
        fs::write(pending_dir.join("baz.md"), "# Baz\n").unwrap();
        // Non-md files are not listed
        fs::write(pending_dir.join("notes.txt"), "notes\n").unwrap();

        let skills = list_staged_skills(&root).unwrap();
        assert_eq!(skills.len(), 3);
        assert!(skills.contains(&"foo".to_string()));
        assert!(skills.contains(&"bar".to_string()));
        assert!(skills.contains(&"baz".to_string()));
        assert!(!skills.contains(&"notes".to_string()));
    }

    #[test]
    fn test_validate_skill_id() {
        assert!(validate_skill_id("foo").is_ok());
        assert!(validate_skill_id("my-skill").is_ok());
        assert!(validate_skill_id("test_skill").is_ok());
        assert!(validate_skill_id("foo/bar").is_err());
        assert!(validate_skill_id("foo\\bar").is_err());
        assert!(validate_skill_id("foo/../bar").is_err());
        assert!(validate_skill_id("").is_err());
    }

    #[test]
    fn test_all_ops_reject_traversal() {
        let (_tmp, root) = setup_test_workspace();
        for bad in ["../x", "a/b", "a\\b"] {
            assert!(diff_staged_skill(&root, bad).is_err(), "{bad}");
            assert!(approve_staged_skill(&root, bad).is_err(), "{bad}");
            assert!(reject_staged_skill(&root, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn test_unified_line_diff_identical() {
        let result =
            unified_line_diff("a.txt", "b.txt", "line1\nline2\n", "line1\nline2\n").unwrap();
        assert!(result.contains("--- a.txt"));
        assert!(result.contains("+++ b.txt"));
        assert!(result.contains(" line1"));
        assert!(result.contains(" line2"));
        // Identical input: no +/- hunks beyond the context lines
        assert!(!result.contains("-line"));
        assert!(!result.contains("+line"));
    }

    #[test]
    fn test_unified_line_diff_additions() {
        let result = unified_line_diff("a.txt", "b.txt", "line1\n", "line1\nline2\n").unwrap();
        assert!(result.contains("+line2"));
    }

    #[test]
    fn test_unified_line_diff_deletions() {
        let result = unified_line_diff("a.txt", "b.txt", "line1\nline2\n", "line1\n").unwrap();
        assert!(result.contains("-line2"));
    }

    #[test]
    fn test_unified_line_diff_modifications() {
        let result = unified_line_diff("a.txt", "b.txt", "old line\n", "new line\n").unwrap();
        assert!(result.contains("-old line"));
        assert!(result.contains("+new line"));
    }

    #[test]
    fn test_approve_staged_skill_creates_live() {
        let (_tmp, root) = setup_test_workspace();

        // Create a staged skill
        let staged_content = "---\nname: test\n---\n\nContent here.\n";
        fs::write(
            root.join(".hypercode/pending/skills/test.md"),
            staged_content,
        )
        .unwrap();

        // Approve it
        let result = approve_staged_skill(&root, "test").unwrap();
        assert!(result.contains("approved"));

        // Verify it moved to live
        let live_path = root.join(".hypercode/skills/test.md");
        assert!(live_path.exists());
        let content = fs::read_to_string(&live_path).unwrap();
        assert_eq!(content, staged_content);

        // Verify it's no longer in pending
        let staged_path = root.join(".hypercode/pending/skills/test.md");
        assert!(!staged_path.exists());
    }

    #[test]
    fn test_approve_fresh_workspace_creates_skills_dir() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        // No .hypercode/skills dir at all
        fs::create_dir_all(root.join(".hypercode/pending/skills")).unwrap();
        fs::write(
            root.join(".hypercode/pending/skills/fresh.md"),
            "---\nname: fresh\n---\nBody\n",
        )
        .unwrap();
        approve_staged_skill(&root, "fresh").unwrap();
        assert!(root.join(".hypercode/skills/fresh.md").exists());
    }

    #[test]
    fn test_approve_staged_skill_backs_up_existing() {
        let (_tmp, root) = setup_test_workspace();

        // Create an existing live skill
        fs::write(root.join(".hypercode/skills/existing.md"), "Old content\n").unwrap();

        // Create a staged replacement
        fs::write(
            root.join(".hypercode/pending/skills/existing.md"),
            "---\nname: existing\n---\n\nNew content\n",
        )
        .unwrap();

        // Approve it
        approve_staged_skill(&root, "existing").unwrap();

        // Verify backup was created
        let backup_path = root.join(".hypercode/skills/existing.md.bak");
        assert!(backup_path.exists());
        let backup_content = fs::read_to_string(&backup_path).unwrap();
        assert_eq!(backup_content, "Old content\n");

        // Verify new content is live
        let live_path = root.join(".hypercode/skills/existing.md");
        let live_content = fs::read_to_string(&live_path).unwrap();
        assert!(live_content.contains("New content"));

        // Pending is gone
        assert!(!root.join(".hypercode/pending/skills/existing.md").exists());
    }

    #[test]
    fn test_approve_refuses_broken_frontmatter() {
        let (_tmp, root) = setup_test_workspace();
        fs::write(
            root.join(".hypercode/pending/skills/bad.md"),
            "No frontmatter at all\n",
        )
        .unwrap();
        let err = approve_staged_skill(&root, "bad").unwrap_err();
        assert!(err.contains("frontmatter"), "{err}");
        // Nothing went live
        assert!(!root.join(".hypercode/skills/bad.md").exists());
    }

    #[test]
    fn test_approve_refuses_name_mismatch() {
        let (_tmp, root) = setup_test_workspace();
        fs::write(
            root.join(".hypercode/pending/skills/wrong.md"),
            "---\nname: other\n---\nBody\n",
        )
        .unwrap();
        let err = approve_staged_skill(&root, "wrong").unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!root.join(".hypercode/skills/wrong.md").exists());
    }

    #[test]
    fn test_reject_staged_skill_removes() {
        let (_tmp, root) = setup_test_workspace();

        // Create a staged skill
        fs::write(root.join(".hypercode/pending/skills/test.md"), "# Test\n").unwrap();

        // Reject it
        let result = reject_staged_skill(&root, "test").unwrap();
        assert!(result.contains("rejected"));

        // Verify it's gone
        let staged_path = root.join(".hypercode/pending/skills/test.md");
        assert!(!staged_path.exists());
    }

    #[test]
    fn test_diff_staged_skill_new() {
        let (_tmp, root) = setup_test_workspace();

        // Create a staged skill (no live version)
        fs::write(
            root.join(".hypercode/pending/skills/new-skill.md"),
            "---\nname: new-skill\n---\n\nBody\n",
        )
        .unwrap();

        let diff = diff_staged_skill(&root, "new-skill").unwrap();
        assert!(diff.contains("(new skill)"), "{diff}");
        assert!(diff.contains("+Body"));
    }

    #[test]
    fn test_diff_staged_skill_modified() {
        let (_tmp, root) = setup_test_workspace();

        fs::write(root.join(".hypercode/skills/mod.md"), "old line\n").unwrap();
        fs::write(root.join(".hypercode/pending/skills/mod.md"), "new line\n").unwrap();

        let diff = diff_staged_skill(&root, "mod").unwrap();
        assert!(diff.contains("-old line"), "{diff}");
        assert!(diff.contains("+new line"), "{diff}");
        assert!(diff.contains("@@"), "hunk header present: {diff}");
    }

    #[test]
    fn test_diff_staged_unknown_lists_ids() {
        let (_tmp, root) = setup_test_workspace();
        fs::write(root.join(".hypercode/pending/skills/known.md"), "x\n").unwrap();
        let err = diff_staged_skill(&root, "nope").unwrap_err();
        assert!(err.contains("known"), "error lists staged ids: {err}");
    }

    #[test]
    fn test_bak_excluded_from_list_skills() {
        let (_tmp, root) = setup_test_workspace();

        // Approve over an existing skill leaves a .bak
        fs::write(root.join(".hypercode/skills/x.md"), "old\n").unwrap();
        fs::write(
            root.join(".hypercode/pending/skills/x.md"),
            "---\nname: x\n---\nnew\n",
        )
        .unwrap();
        approve_staged_skill(&root, "x").unwrap();
        assert!(root.join(".hypercode/skills/x.md.bak").exists());

        // list_skills must not surface the .bak as a loadable skill
        let listings = crate::conventions::list_skills(&root);
        assert!(
            listings
                .iter()
                .all(|l| l.skill.name != "x.md.bak" && l.skill.name != "x.bak"),
            "bak leaked into listings: {:?}",
            listings.iter().map(|l| &l.skill.name).collect::<Vec<_>>()
        );

        // load_skill on the stem finds the live skill
        assert!(crate::conventions::load_skill(&root, "x").is_some());
    }

    #[test]
    fn test_symlink_escape_detected() {
        let (tmp, root) = setup_test_workspace();

        // Create a target truly outside the workspace (not just a sibling dir)
        let outside_tmp = TempDir::new().unwrap();
        let outside = outside_tmp.path().join("secret.md");
        fs::write(&outside, "secret\n").unwrap();

        // Create a symlink inside pending that points outside the workspace
        let link_path = root.join(".hypercode/pending/skills/escape.md");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link_path).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&outside, &link_path).unwrap();

        // diff should detect the escape
        let result = diff_staged_skill(&root, "escape");
        let err_msg = match result {
            Ok(d) => panic!("symlink escape not detected, got diff: {}", d),
            Err(e) => e,
        };
        assert!(
            err_msg.contains("outside workspace root"),
            "wrong error message: {}",
            err_msg
        );

        // Clean up
        drop(tmp);
        drop(outside_tmp);
    }

    #[test]
    fn test_diff_hunk_header_exact_output() {
        // Exact-output regression: the @@ header was once inserted between
        // --- and +++ (malformed). This pins the full string so placement,
        // counts, and body markers can never silently regress.
        let result = unified_line_diff(
            "a.txt",
            "b.txt",
            "line1\nold\nline3\n",
            "line1\nnew\nline3\n",
        )
        .unwrap();
        let expected = "--- a.txt\n+++ b.txt\n@@ -1,3 +1,3 @@\n line1\n-old\n+new\n line3\n";
        assert_eq!(result, expected, "exact unified diff output");
    }

    #[test]
    fn test_diff_identical_no_changes() {
        let (_tmp, root) = setup_test_workspace();
        fs::write(root.join(".hypercode/skills/same.md"), "content\n").unwrap();
        fs::write(root.join(".hypercode/pending/skills/same.md"), "content\n").unwrap();
        let diff = diff_staged_skill(&root, "same").unwrap();
        assert_eq!(diff, "(no changes)");
    }

    #[test]
    fn test_diff_new_skill_footer() {
        let (_tmp, root) = setup_test_workspace();
        fs::write(
            root.join(".hypercode/pending/skills/new.md"),
            "---\nname: new\n---\nBody\n",
        )
        .unwrap();
        let diff = diff_staged_skill(&root, "new").unwrap();
        assert!(
            diff.contains("(new skill)"),
            "new skill diff should have footer: {}",
            diff
        );
    }

    #[test]
    fn test_legacy_live_reserved_stem_still_lists_and_loads() {
        // Reserved stems apply to WRITES only — a pre-existing live
        // diff.md (created before the reservation) still lists and loads.
        let (_tmp, root) = setup_test_workspace();
        fs::write(
            root.join(".hypercode/skills/diff.md"),
            "---\nname: diff\n---\nA legacy skill shadowing nothing (the subcommand wins at parse time).\n",
        )
        .unwrap();
        let listings = crate::conventions::list_skills(&root);
        assert!(
            listings.iter().any(|l| l.skill.name == "diff"),
            "legacy reserved-stem skill must still list: {:?}",
            listings.iter().map(|l| &l.skill.name).collect::<Vec<_>>()
        );
        let skill = crate::conventions::load_skill(&root, "diff");
        assert!(skill.is_some(), "legacy diff.md should still load");
        assert_eq!(skill.unwrap().name, "diff");
    }
}
