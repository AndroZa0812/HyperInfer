//! Turn-level checkpoints for undo/redo and fork.
//! Uses Git temporary-index snapshots for file state.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckpointScope {
    #[default]
    Both,
    Files,
    Conversation,
}

impl CheckpointScope {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "both" => Some(Self::Both),
            "files" | "file" => Some(Self::Files),
            "conversation" | "conv" | "chat" | "history" => Some(Self::Conversation),
            _ => None,
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Files => "files",
            Self::Conversation => "conversation",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCheckpoint {
    pub turn_index: usize,
    pub timestamp: DateTime<Utc>,
    pub tree_sha: Option<String>,
    pub backup_dir: Option<PathBuf>,
    pub history_len: usize,
    pub modified_files: Vec<String>,
    pub prompt_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewindResult {
    pub target_turn: usize,
    pub scope: CheckpointScope,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub truncated_messages: usize,
    pub new_history_len: usize,
}

struct TempIndexGuard(PathBuf);
impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn make_temp_index() -> (String, TempIndexGuard) {
    let path = env::temp_dir().join(format!("hypercode-index-{}", uuid::Uuid::new_v4()));
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    let s = path.to_string_lossy().to_string();
    (s, TempIndexGuard(path))
}

fn git(args: &[&str], index: Option<&str>, cwd: &PathBuf) -> Result<String, String> {
    let mut c = Command::new("git");
    c.args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    if let Some(i) = index {
        c.env("GIT_INDEX_FILE", i);
    } else {
        c.env_remove("GIT_INDEX_FILE");
    }
    let out = c.output().map_err(|e| format!("git failed: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "git failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub struct CheckpointManager {
    workspace_root: PathBuf,
    session_id: String,
    is_git_repo: bool,
    checkpoints: Vec<TurnCheckpoint>,
    /// False for subagents: they must never snapshot or restore the workspace.
    enabled: bool,
}

impl CheckpointManager {
    pub fn new(workspace_root: impl Into<PathBuf>, session_id: impl Into<String>) -> Self {
        let workspace_root = workspace_root.into();
        let session_id = session_id.into();
        let is_git_repo = Command::new("git")
            .args(["rev-parse", "--is-inside-work-tree"])
            .current_dir(&workspace_root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
            .unwrap_or(false);
        Self {
            workspace_root,
            session_id,
            is_git_repo,
            checkpoints: Vec::new(),
            enabled: true,
        }
    }

    /// A manager for child agents: every operation is a no-op, so subagent
    /// turns never snapshot or restore the workspace.
    pub fn disabled(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            session_id: String::new(),
            is_git_repo: false,
            checkpoints: Vec::new(),
            enabled: false,
        }
    }

    pub fn is_git_repo(&self) -> bool {
        self.is_git_repo
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn set_session_id(&mut self, id: String) {
        self.session_id = id;
    }
    pub fn list(&self) -> &[TurnCheckpoint] {
        &self.checkpoints
    }
    pub fn get(&self, turn_index: usize) -> Option<&TurnCheckpoint> {
        self.checkpoints.iter().find(|c| c.turn_index == turn_index)
    }
    pub fn latest(&self) -> Option<&TurnCheckpoint> {
        self.checkpoints.last()
    }
    pub fn truncate_from(&mut self, turn_index: usize) {
        if !self.enabled {
            return;
        }
        self.checkpoints.retain(|c| c.turn_index < turn_index);
    }
    pub fn clone_up_to(&self, new_session_id: impl Into<String>, max_turn: usize) -> Self {
        let new_session_id = new_session_id.into();
        let checkpoints = self
            .checkpoints
            .iter()
            .filter(|c| c.turn_index <= max_turn)
            .cloned()
            .collect();
        Self {
            workspace_root: self.workspace_root.clone(),
            session_id: new_session_id,
            is_git_repo: self.is_git_repo,
            checkpoints,
            enabled: self.enabled,
        }
    }
    pub fn format_list(&self) -> String {
        if self.checkpoints.is_empty() {
            return "No checkpoints.".to_string();
        }
        self.checkpoints
            .iter()
            .map(|cp| {
                let files = if cp.modified_files.is_empty() {
                    "no changes".to_string()
                } else {
                    cp.modified_files.join(", ")
                };
                format!("Turn {}: {} ({})", cp.turn_index, cp.timestamp, files)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn git_snapshot_tree(&self) -> Result<String, String> {
        let (idx, _guard) = make_temp_index();
        let _ = git(&["read-tree", "HEAD"], Some(&idx), &self.workspace_root);
        git(&["add", "-A"], Some(&idx), &self.workspace_root)?;
        let _ = git(
            &["rm", "-rf", "--cached", "--ignore-unmatch", ".hypercode"],
            Some(&idx),
            &self.workspace_root,
        );
        git(&["write-tree"], Some(&idx), &self.workspace_root)
    }

    pub fn capture_before_turn(
        &mut self,
        turn_index: usize,
        history_len: usize,
        prompt_preview: Option<String>,
    ) -> Result<TurnCheckpoint, String> {
        if !self.enabled {
            return Ok(TurnCheckpoint {
                turn_index,
                timestamp: Utc::now(),
                tree_sha: None,
                backup_dir: None,
                history_len,
                modified_files: Vec::new(),
                prompt_preview,
            });
        }
        if !self.is_git_repo {
            return self.capture_before_turn_non_git(turn_index, history_len, prompt_preview);
        }
        let tree_sha = Some(self.git_snapshot_tree()?);
        let cp = TurnCheckpoint {
            turn_index,
            timestamp: Utc::now(),
            tree_sha,
            backup_dir: None,
            history_len,
            modified_files: Vec::new(),
            prompt_preview,
        };
        self.checkpoints.push(cp.clone());
        Ok(cp)
    }

    pub fn finalize_turn(&mut self, turn_index: usize) {
        if !self.enabled {
            return;
        }
        if !self.is_git_repo {
            self.finalize_turn_non_git(turn_index);
            return;
        }
        let idx = match self
            .checkpoints
            .iter()
            .position(|c| c.turn_index == turn_index)
        {
            Some(i) => i,
            None => return,
        };
        let before = match self.checkpoints[idx].tree_sha.clone() {
            Some(s) => s,
            None => return,
        };
        let after = match self.git_snapshot_tree() {
            Ok(s) => s,
            Err(_) => return,
        };
        if before == after {
            return;
        }
        let names = match git(
            &["diff-tree", "-r", "--name-only", &before, &after],
            None,
            &self.workspace_root,
        ) {
            Ok(n) => n,
            Err(_) => return,
        };
        self.checkpoints[idx].modified_files = names
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect();
    }

    fn validate_tree_sha(sha: &str) -> Result<(), String> {
        if sha.is_empty() || sha.len() > 64 {
            return Err(format!("invalid tree sha length: {}", sha.len()));
        }
        for c in sha.chars() {
            if !c.is_ascii_hexdigit() {
                return Err(format!("invalid tree sha char: {}", c));
            }
        }
        Ok(())
    }

    fn is_safe_rel_path(rel: &str) -> bool {
        let p = Path::new(rel);
        let mut comps = p.components();
        let first = match comps.next() {
            Some(Component::Normal(n)) => n,
            _ => return false,
        };
        if first == std::ffi::OsStr::new(".git") || first == std::ffi::OsStr::new(".hypercode") {
            return false;
        }
        for comp in comps {
            match comp {
                Component::Normal(_) => {}
                _ => return false,
            }
        }
        true
    }

    pub fn restore_files(&self, turn_index: usize) -> Result<(Vec<String>, Vec<String>), String> {
        if !self.enabled {
            return Ok((Vec::new(), Vec::new()));
        }
        let cp = self
            .get(turn_index)
            .ok_or_else(|| format!("no checkpoint for turn {}", turn_index))?;

        if !self.is_git_repo {
            return self.restore_files_non_git(cp);
        }

        let cp_sha = cp
            .tree_sha
            .as_ref()
            .ok_or_else(|| format!("checkpoint {} has no tree_sha", turn_index))?;
        Self::validate_tree_sha(cp_sha)?;

        let current_sha = self.git_snapshot_tree()?;
        if cp_sha == &current_sha {
            return Ok((Vec::new(), Vec::new()));
        }

        let diff = git(
            &["diff-tree", "-r", "--name-status", cp_sha, &current_sha],
            None,
            &self.workspace_root,
        )?;

        let mut to_remove = Vec::new();
        let mut restored = Vec::new();
        for line in diff.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let status = parts[0];
            let path = parts[1];
            if !Self::is_safe_rel_path(path) {
                continue;
            }
            if status == "A" {
                to_remove.push(path.to_string());
            } else {
                restored.push(path.to_string());
            }
        }

        let mut removed = Vec::new();
        for path in &to_remove {
            let full = self.workspace_root.join(path);
            if !full.starts_with(&self.workspace_root) {
                continue;
            }
            if full.is_file() && fs::remove_file(&full).is_ok() {
                removed.push(path.clone());
            }
            let mut parent = full.parent();
            while let Some(p) = parent {
                if p == self.workspace_root.as_path() {
                    break;
                }
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name == ".git" || name == ".hypercode" {
                        break;
                    }
                }
                match fs::read_dir(p) {
                    Ok(mut entries) => {
                        if entries.next().is_none() {
                            let _ = fs::remove_dir(p);
                        } else {
                            break;
                        }
                    }
                    Err(_) => break,
                }
                parent = p.parent();
            }
        }

        let (idx, _guard) = make_temp_index();
        git(&["read-tree", cp_sha], Some(&idx), &self.workspace_root)?;
        git(
            &["checkout-index", "-a", "-f"],
            Some(&idx),
            &self.workspace_root,
        )?;

        Ok((restored, removed))
    }

    fn sanitize_session_id(id: &str) -> String {
        let s: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if s.is_empty() {
            "session".to_string()
        } else {
            s
        }
    }

    fn backup_dir_for_turn(&self, turn_index: usize) -> PathBuf {
        self.workspace_root
            .join(".hypercode")
            .join("checkpoints")
            .join(Self::sanitize_session_id(&self.session_id))
            .join(format!("turn_{}", turn_index))
    }

    fn list_workspace_files(&self) -> Result<Vec<String>, String> {
        let mut files = Vec::new();
        let skip_dirs = [".git", ".hypercode", "target", "node_modules"];
        fn walk(
            dir: &Path,
            base: &Path,
            skip_dirs: &[&str],
            files: &mut Vec<String>,
        ) -> Result<(), String> {
            let entries =
                fs::read_dir(dir).map_err(|e| format!("read_dir {}: {}", dir.display(), e))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("entry: {}", e))?;
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if path.is_dir() {
                    if skip_dirs.contains(&name.as_str()) {
                        continue;
                    }
                    walk(&path, base, skip_dirs, files)?;
                } else if path.is_file() {
                    if let Ok(rel) = path.strip_prefix(base) {
                        files.push(rel.to_string_lossy().to_string());
                    }
                }
            }
            Ok(())
        }
        walk(
            &self.workspace_root,
            &self.workspace_root,
            &skip_dirs,
            &mut files,
        )?;
        Ok(files)
    }

    fn capture_before_turn_non_git(
        &mut self,
        turn_index: usize,
        history_len: usize,
        prompt_preview: Option<String>,
    ) -> Result<TurnCheckpoint, String> {
        let backup_dir = self.backup_dir_for_turn(turn_index);
        if backup_dir.exists() {
            let _ = fs::remove_dir_all(&backup_dir);
        }
        fs::create_dir_all(&backup_dir).map_err(|e| format!("create backup dir: {}", e))?;

        let files = self.list_workspace_files()?;
        for rel in &files {
            let src = self.workspace_root.join(rel);
            let dst = backup_dir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create dir: {}", e))?;
            }
            fs::copy(&src, &dst).map_err(|e| format!("copy {}: {}", rel, e))?;
        }

        let manifest_path = backup_dir.join(".hypercode_manifest.json");
        let manifest = serde_json::to_string_pretty(&files)
            .map_err(|e| format!("serialize manifest: {}", e))?;
        fs::write(&manifest_path, manifest).map_err(|e| format!("write manifest: {}", e))?;

        let cp = TurnCheckpoint {
            turn_index,
            timestamp: Utc::now(),
            tree_sha: None,
            backup_dir: Some(backup_dir),
            history_len,
            modified_files: Vec::new(),
            prompt_preview,
        };
        self.checkpoints.push(cp.clone());
        Ok(cp)
    }

    fn finalize_turn_non_git(&mut self, turn_index: usize) {
        let idx = match self
            .checkpoints
            .iter()
            .position(|c| c.turn_index == turn_index)
        {
            Some(i) => i,
            None => return,
        };
        let backup_dir = match &self.checkpoints[idx].backup_dir {
            Some(d) => d.clone(),
            None => return,
        };

        let manifest_path = backup_dir.join(".hypercode_manifest.json");
        let manifest_content = match fs::read_to_string(&manifest_path) {
            Ok(c) => c,
            Err(_) => return,
        };
        let backup_files: Vec<String> = match serde_json::from_str(&manifest_content) {
            Ok(v) => v,
            Err(_) => return,
        };

        let current_files = match self.list_workspace_files() {
            Ok(f) => f,
            Err(_) => return,
        };

        let mut modified = Vec::new();
        for rel in &backup_files {
            let backup_path = backup_dir.join(rel);
            let current_path = self.workspace_root.join(rel);
            if !current_path.exists() {
                modified.push(rel.clone());
                continue;
            }
            let backup_content = match fs::read(&backup_path) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let current_content = match fs::read(&current_path) {
                Ok(c) => c,
                Err(_) => continue,
            };
            if backup_content != current_content {
                modified.push(rel.clone());
            }
        }
        for rel in &current_files {
            if !backup_files.contains(rel) {
                modified.push(rel.clone());
            }
        }

        self.checkpoints[idx].modified_files = modified;
    }

    fn restore_files_non_git(
        &self,
        cp: &TurnCheckpoint,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let backup_dir = cp
            .backup_dir
            .as_ref()
            .ok_or_else(|| format!("checkpoint {} has no backup_dir", cp.turn_index))?
            .clone();

        let manifest_path = backup_dir.join(".hypercode_manifest.json");
        let manifest_content =
            fs::read_to_string(&manifest_path).map_err(|e| format!("read manifest: {}", e))?;
        let backup_files: Vec<String> = serde_json::from_str(&manifest_content)
            .map_err(|e| format!("parse manifest: {}", e))?;

        let current_files = self.list_workspace_files()?;

        let mut removed = Vec::new();
        for rel in &current_files {
            if !backup_files.contains(rel) {
                let path = self.workspace_root.join(rel);
                if path.is_file() && fs::remove_file(&path).is_ok() {
                    removed.push(rel.clone());
                }
            }
        }

        let mut restored = Vec::new();
        for rel in &backup_files {
            if !Self::is_safe_rel_path(rel) {
                continue;
            }
            let backup_path = backup_dir.join(rel);
            let current_path = self.workspace_root.join(rel);
            if let Some(parent) = current_path.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("create dir: {}", e))?;
            }
            if fs::copy(&backup_path, &current_path).is_ok() {
                restored.push(rel.clone());
            }
        }

        Ok((restored, removed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .map_err(|e| format!("git failed: {}", e))?;
        if !out.status.success() {
            return Err(format!(
                "git failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn init_git_repo(dir: &Path) {
        run_git(dir, &["init"]).unwrap();
        run_git(dir, &["config", "user.email", "test@example.com"]).unwrap();
        run_git(dir, &["config", "user.name", "Test"]).unwrap();
    }

    fn git_head_sha(dir: &Path) -> String {
        run_git(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    fn git_cached_diff(dir: &Path) -> String {
        run_git(dir, &["diff", "--cached"]).unwrap()
    }

    #[test]
    fn test_git_snapshot_and_restore_preserves_head_and_index() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        init_git_repo(dir);

        // Create initial files and commit
        fs::write(dir.join("a.txt"), "v1").unwrap();
        fs::write(dir.join("b.txt"), "b1").unwrap();
        run_git(dir, &["add", "a.txt", "b.txt"]).unwrap();
        run_git(dir, &["commit", "-m", "initial"]).unwrap();

        let head_before = git_head_sha(dir);

        // Stage a separate change to b.txt in the REAL git index
        fs::write(dir.join("b.txt"), "b-staged").unwrap();
        run_git(dir, &["add", "b.txt"]).unwrap();
        let cached_before = git_cached_diff(dir);
        assert!(cached_before.contains("b-staged"), "b.txt should be staged");

        // Now use CheckpointManager
        let mut mgr = CheckpointManager::new(dir, "test-session");
        assert!(mgr.is_git_repo(), "Should detect git repo");

        // Capture checkpoint for turn 1
        mgr.capture_before_turn(1, 1, Some("edit files".into()))
            .unwrap();

        // Modify files after checkpoint
        fs::write(dir.join("a.txt"), "v2").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/new.txt"), "new").unwrap();
        fs::create_dir_all(dir.join(".hypercode")).unwrap();
        fs::write(dir.join(".hypercode/keep.txt"), "keep").unwrap();

        // Finalize turn to detect changes
        mgr.finalize_turn(1);
        let cp = mgr.get(1).unwrap();
        assert!(
            cp.modified_files.contains(&"a.txt".to_string()),
            "Should detect a.txt modified"
        );
        assert!(
            cp.modified_files.contains(&"sub/new.txt".to_string()),
            "Should detect sub/new.txt added"
        );
        assert!(
            !cp.modified_files
                .contains(&".hypercode/keep.txt".to_string()),
            "Should NOT detect .hypercode/keep.txt"
        );

        // Restore files
        let (restored, removed) = mgr.restore_files(1).unwrap();
        assert!(
            restored.contains(&"a.txt".to_string()),
            "Should restore a.txt"
        );
        assert!(
            removed.contains(&"sub/new.txt".to_string()),
            "Should remove sub/new.txt"
        );

        // Verify a.txt is restored to original content
        let a_content = fs::read_to_string(dir.join("a.txt")).unwrap();
        assert_eq!(a_content, "v1", "a.txt should be restored to v1");

        // Verify sub/new.txt is removed and sub/ is pruned
        assert!(
            !dir.join("sub/new.txt").exists(),
            "sub/new.txt should be removed"
        );
        assert!(
            !dir.join("sub").exists(),
            "Empty sub/ directory should be pruned"
        );

        // Verify .hypercode/keep.txt is preserved
        assert!(
            dir.join(".hypercode/keep.txt").exists(),
            ".hypercode/keep.txt should be preserved"
        );

        // Verify .git is preserved
        assert!(dir.join(".git").exists(), ".git should be preserved");

        // Verify HEAD is unchanged
        let head_after = git_head_sha(dir);
        assert_eq!(
            head_before, head_after,
            "git HEAD should be unchanged after restore"
        );

        // Verify the real git index still has the staged change
        let cached_after = git_cached_diff(dir);
        assert!(
            cached_after.contains("b-staged"),
            "Real git index should still have b-staged"
        );
    }

    #[test]
    fn test_non_git_fallback_backup_and_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        // No .git directory - should use non-git fallback
        let mut mgr = CheckpointManager::new(dir, "../escape/../../evil");
        assert!(!mgr.is_git_repo(), "Should NOT detect git repo");

        // Verify backup dir is safely inside workspace
        let backup_dir = dir
            .join(".hypercode")
            .join("checkpoints")
            .join("escapeevil");
        assert!(
            backup_dir.starts_with(dir),
            "Backup dir should be inside workspace"
        );

        // Create initial files
        fs::write(dir.join("hello.txt"), "initial").unwrap();
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/file.txt"), "n1").unwrap();

        // Capture checkpoint
        mgr.capture_before_turn(1, 1, None).unwrap();

        // Modify files
        fs::write(dir.join("hello.txt"), "changed").unwrap();
        fs::remove_file(dir.join("nested/file.txt")).unwrap();
        fs::write(dir.join("extra.txt"), "temp").unwrap();

        // Finalize turn
        mgr.finalize_turn(1);
        let cp = mgr.get(1).unwrap();
        assert!(
            !cp.modified_files.is_empty(),
            "Should detect modified files"
        );

        // Restore
        let (restored, removed) = mgr.restore_files(1).unwrap();
        assert!(
            restored.contains(&"hello.txt".to_string()),
            "Should restore hello.txt"
        );
        assert!(
            restored.contains(&"nested/file.txt".to_string()),
            "Should restore nested/file.txt"
        );
        assert!(
            removed.contains(&"extra.txt".to_string()),
            "Should remove extra.txt"
        );

        // Verify content
        assert_eq!(
            fs::read_to_string(dir.join("hello.txt")).unwrap(),
            "initial"
        );
        assert_eq!(
            fs::read_to_string(dir.join("nested/file.txt")).unwrap(),
            "n1"
        );
        assert!(!dir.join("extra.txt").exists());
    }

    #[test]
    fn test_checkpoint_scope_parse() {
        assert_eq!(
            CheckpointScope::parse_str("both"),
            Some(CheckpointScope::Both)
        );
        assert_eq!(
            CheckpointScope::parse_str("BOTH"),
            Some(CheckpointScope::Both)
        );
        assert_eq!(
            CheckpointScope::parse_str("files"),
            Some(CheckpointScope::Files)
        );
        assert_eq!(
            CheckpointScope::parse_str("file"),
            Some(CheckpointScope::Files)
        );
        assert_eq!(
            CheckpointScope::parse_str("FILES"),
            Some(CheckpointScope::Files)
        );
        assert_eq!(
            CheckpointScope::parse_str("conversation"),
            Some(CheckpointScope::Conversation)
        );
        assert_eq!(
            CheckpointScope::parse_str("conv"),
            Some(CheckpointScope::Conversation)
        );
        assert_eq!(
            CheckpointScope::parse_str("chat"),
            Some(CheckpointScope::Conversation)
        );
        assert_eq!(
            CheckpointScope::parse_str("history"),
            Some(CheckpointScope::Conversation)
        );
        assert_eq!(
            CheckpointScope::parse_str("CONVERSATION"),
            Some(CheckpointScope::Conversation)
        );
        assert_eq!(CheckpointScope::parse_str("invalid"), None);
        assert_eq!(
            CheckpointScope::parse_str("  files  "),
            Some(CheckpointScope::Files)
        );
    }

    #[test]
    fn test_checkpoint_scope_as_str() {
        assert_eq!(CheckpointScope::Both.as_str(), "both");
        assert_eq!(CheckpointScope::Files.as_str(), "files");
        assert_eq!(CheckpointScope::Conversation.as_str(), "conversation");
    }

    #[test]
    fn test_checkpoint_manager_list_and_get() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mgr = CheckpointManager::new(tmp.path(), "test");

        mgr.capture_before_turn(1, 1, None).unwrap();
        mgr.capture_before_turn(2, 2, None).unwrap();
        mgr.capture_before_turn(3, 3, None).unwrap();

        assert_eq!(mgr.list().len(), 3);
        assert!(mgr.get(1).is_some());
        assert!(mgr.get(2).is_some());
        assert!(mgr.get(3).is_some());
        assert!(mgr.get(4).is_none());
        assert_eq!(mgr.latest().unwrap().turn_index, 3);
    }

    #[test]
    fn test_checkpoint_manager_truncate() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mgr = CheckpointManager::new(tmp.path(), "test");

        mgr.capture_before_turn(1, 1, None).unwrap();
        mgr.capture_before_turn(2, 2, None).unwrap();
        mgr.capture_before_turn(3, 3, None).unwrap();

        mgr.truncate_from(2);
        assert_eq!(mgr.list().len(), 1);
        assert_eq!(mgr.list()[0].turn_index, 1);
    }

    #[test]
    fn test_checkpoint_manager_clone_up_to() {
        let tmp = tempfile::tempdir().unwrap();
        let mut mgr = CheckpointManager::new(tmp.path(), "original");

        mgr.capture_before_turn(1, 1, None).unwrap();
        mgr.capture_before_turn(2, 2, None).unwrap();
        mgr.capture_before_turn(3, 3, None).unwrap();

        let forked = mgr.clone_up_to("forked-session", 2);
        assert_eq!(forked.session_id(), "forked-session");
        assert_eq!(forked.list().len(), 2);
        assert_eq!(forked.list()[0].turn_index, 1);
        assert_eq!(forked.list()[1].turn_index, 2);
    }

    #[test]
    fn test_sanitize_session_id() {
        assert_eq!(
            CheckpointManager::sanitize_session_id("../escape/../../evil"),
            "escapeevil"
        );
        assert_eq!(
            CheckpointManager::sanitize_session_id("test-session_123"),
            "test-session_123"
        );
        assert_eq!(CheckpointManager::sanitize_session_id(""), "session");
        assert_eq!(CheckpointManager::sanitize_session_id("a/b/c"), "abc");
    }
}
