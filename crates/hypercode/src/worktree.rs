//! Git worktree management for isolated agent coding sessions.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum WorktreeError {
    #[error("invalid worktree name: {0}")]
    InvalidName(String),
    #[error("not a git repo: {0}")]
    NotAGitRepo(String),
    #[error("git command failed: {0}")]
    GitCommandFailed(String),
    #[error("io error: {0}")]
    Io(String),
    #[error("worktree already exists: {0}")]
    AlreadyExists(String),
    #[error("merge conflict: {0}")]
    MergeConflict(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub name: String,
    pub branch: String,
    pub base_branch: String,
    pub base_commit: String,
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct WorktreeStatus {
    pub active: bool,
    pub info: Option<WorktreeInfo>,
    pub diff_stat: String,
    pub dirty_files: usize,
}

pub fn validate_worktree_name(name: &str) -> Result<(), WorktreeError> {
    if name.is_empty() {
        return Err(WorktreeError::InvalidName("name is empty".to_string()));
    }
    if name.len() > 64 {
        return Err(WorktreeError::InvalidName(
            "name exceeds 64 characters".to_string(),
        ));
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err(WorktreeError::InvalidName(format!(
            "name must start with alphanumeric, got '{}'",
            first
        )));
    }
    for c in chars {
        if !c.is_ascii_alphanumeric() && c != '-' && c != '_' {
            return Err(WorktreeError::InvalidName(format!(
                "name contains invalid character '{}'",
                c
            )));
        }
    }
    Ok(())
}

/// Build a git command that is isolated from the caller's git environment.
///
/// When `cargo test` runs inside a git hook (e.g. lefthook pre-commit), Git sets
/// `GIT_DIR`, `GIT_INDEX_FILE`, `GIT_WORK_TREE`, `GIT_PREFIX`, `GIT_COMMON_DIR`,
/// etc. in the environment. These override `git -C <path>` and cause tests that
/// create temporary repos to fail. This helper clears those variables so that
/// every git invocation operates on the intended repository.
fn git_command(repo_root: &Path) -> Command {
    let mut cmd = Command::new("git");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    cmd.arg("-C").arg(repo_root);
    cmd
}

fn git_output(repo_root: &Path, args: &[&str]) -> Result<String, WorktreeError> {
    let output = git_command(repo_root)
        .args(args)
        .output()
        .map_err(|e| WorktreeError::GitCommandFailed(format!("failed to run git: {}", e)))?;
    if !output.status.success() {
        return Err(WorktreeError::GitCommandFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_output_optional(repo_root: &Path, args: &[&str]) -> Result<Option<String>, WorktreeError> {
    let output = git_command(repo_root)
        .args(args)
        .output()
        .map_err(|e| WorktreeError::GitCommandFailed(format!("failed to run git: {}", e)))?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(if stdout.is_empty() {
        None
    } else {
        Some(stdout)
    })
}

#[derive(Debug, Clone)]
pub struct WorktreeManager {
    info: WorktreeInfo,
}

impl WorktreeManager {
    pub fn create(repo_root: impl AsRef<Path>, name: &str) -> Result<Self, WorktreeError> {
        let repo_root = repo_root.as_ref();
        validate_worktree_name(name)?;
        let toplevel = git_output(repo_root, &["rev-parse", "--show-toplevel"])
            .map_err(|_| WorktreeError::NotAGitRepo(repo_root.display().to_string()))?;
        let toplevel_path = Path::new(&toplevel);
        let base_commit = git_output(toplevel_path, &["rev-parse", "HEAD"])?;
        let base_branch = git_output(toplevel_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
        let git_common_dir = git_output(toplevel_path, &["rev-parse", "--git-common-dir"])?;
        let git_common_path = if Path::new(&git_common_dir).is_absolute() {
            PathBuf::from(git_common_dir)
        } else {
            toplevel_path.join(&git_common_dir)
        };
        let worktree_dir = git_common_path.join("hypercode-worktrees").join(name);
        if worktree_dir.exists() {
            return Err(WorktreeError::AlreadyExists(
                worktree_dir.display().to_string(),
            ));
        }
        std::fs::create_dir_all(git_common_path.join("hypercode-worktrees"))
            .map_err(|e| WorktreeError::Io(e.to_string()))?;
        let branch_name = format!("hypercode/{}", name);
        git_output(
            toplevel_path,
            &[
                "worktree",
                "add",
                "-b",
                &branch_name,
                worktree_dir.to_str().unwrap(),
                "HEAD",
            ],
        )?;
        let canonical = worktree_dir
            .canonicalize()
            .map_err(|e| WorktreeError::Io(e.to_string()))?;
        let info = WorktreeInfo {
            name: name.to_string(),
            branch: branch_name,
            base_branch,
            base_commit,
            repo_root: toplevel_path.to_path_buf(),
            worktree_path: canonical,
        };
        Ok(Self { info })
    }

    pub fn worktree_path(&self) -> &Path {
        &self.info.worktree_path
    }

    pub fn info(&self) -> &WorktreeInfo {
        &self.info
    }

    pub fn diff_summary(&self) -> Result<String, WorktreeError> {
        let diff = git_output_optional(
            &self.info.worktree_path,
            &["diff", "--stat", &self.info.base_commit],
        )?;
        let untracked = git_output_optional(
            &self.info.worktree_path,
            &["status", "--short", "--untracked-files=all"],
        )?;
        let mut result = String::new();
        if let Some(d) = diff {
            result.push_str(&d);
        }
        if let Some(u) = untracked {
            if !result.is_empty() {
                result.push('\n');
            }
            result.push_str("Untracked files:\n");
            result.push_str(&u);
        }
        if result.is_empty() {
            result = "No changes".to_string();
        }
        Ok(result)
    }

    pub fn merge_into_base(&self) -> Result<String, WorktreeError> {
        let porcelain = git_output_optional(&self.info.worktree_path, &["status", "--porcelain"])?;
        if let Some(p) = porcelain {
            if !p.is_empty() {
                git_output(&self.info.worktree_path, &["add", "-A"])?;
                // Use --no-verify so the internal worktree commit doesn't trigger
                // recursive lefthook hooks when running inside a git hook.
                git_output(
                    &self.info.worktree_path,
                    &[
                        "-c",
                        "user.name=HyperCode",
                        "-c",
                        "user.email=hypercode@local",
                        "commit",
                        "--no-verify",
                        "-m",
                        &format!("hypercode: worktree {}", self.info.name),
                    ],
                )?;
            }
        }
        let result = git_command(&self.info.repo_root)
            .args(["merge", "--no-edit", &self.info.branch])
            .output()
            .map_err(|e| {
                WorktreeError::GitCommandFailed(format!("failed to run git merge: {}", e))
            })?;
        if !result.status.success() {
            let _ = git_command(&self.info.repo_root)
                .args(["merge", "--abort"])
                .output();
            return Err(WorktreeError::MergeConflict(
                String::from_utf8_lossy(&result.stderr).trim().to_string(),
            ));
        }
        let stdout = String::from_utf8_lossy(&result.stdout).trim().to_string();
        let _ = self.cleanup(true);
        Ok(stdout)
    }

    pub fn cleanup(&self, force: bool) -> Result<(), WorktreeError> {
        let mut remove_args = vec!["worktree", "remove"];
        if force {
            remove_args.push("--force");
        }
        remove_args.push(self.info.worktree_path.to_str().unwrap());
        let _ = git_output(&self.info.repo_root, &remove_args);
        let mut branch_args = vec!["branch"];
        if force {
            branch_args.push("-D");
        } else {
            branch_args.push("-d");
        }
        branch_args.push(&self.info.branch);
        let _ = git_output(&self.info.repo_root, &branch_args);
        Ok(())
    }

    pub fn confined_tool_context(
        &self,
        base_ctx: &crate::tool::ToolContext,
    ) -> crate::tool::ToolContext {
        let mut ctx = base_ctx.clone();
        ctx.workspace_root = self.info.worktree_path.clone();
        ctx.sandbox_policy =
            crate::sandbox::SandboxPolicy::restricted_for_workspace(&self.info.worktree_path);
        ctx
    }

    /// Stage all changes and commit with `--no-verify` only when the worktree is dirty.
    /// Returns `Ok(true)` if a commit was made, `Ok(false)` if the worktree was clean.
    /// Whether the worktree's branch is ahead of the base commit (e.g. the
    /// worker committed through bash rather than the settle path).
    pub fn has_commits_ahead(&self) -> Result<bool, WorktreeError> {
        let head = git_output(&self.info.worktree_path, &["rev-parse", "HEAD"])?;
        Ok(head.trim() != self.info.base_commit.trim())
    }

    pub fn commit_if_dirty(&self, message: &str) -> Result<bool, WorktreeError> {
        let porcelain = git_output_optional(&self.info.worktree_path, &["status", "--porcelain"])?;
        if porcelain.as_ref().map(|p| p.is_empty()).unwrap_or(true) {
            return Ok(false);
        }
        git_output(&self.info.worktree_path, &["add", "-A"])?;
        git_output(
            &self.info.worktree_path,
            &[
                "-c",
                "user.name=HyperCode",
                "-c",
                "user.email=hypercode@local",
                "commit",
                "--no-verify",
                "-m",
                message,
            ],
        )?;
        Ok(true)
    }

    pub fn diff_full(&self) -> Result<String, WorktreeError> {
        git_output(&self.info.worktree_path, &["diff", &self.info.base_commit])
    }

    pub fn status(&self) -> Result<WorktreeStatus, WorktreeError> {
        let diff_stat = self.diff_summary()?;
        let porcelain = git_output_optional(&self.info.worktree_path, &["status", "--porcelain"])?;
        let dirty_files = porcelain.as_ref().map(|p| p.lines().count()).unwrap_or(0);
        Ok(WorktreeStatus {
            active: true,
            info: Some(self.info.clone()),
            diff_stat,
            dirty_files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_worktree_name_valid() {
        assert!(validate_worktree_name("test").is_ok());
        assert!(validate_worktree_name("test-123").is_ok());
        assert!(validate_worktree_name("test_abc").is_ok());
        assert!(validate_worktree_name("a").is_ok());
        assert!(validate_worktree_name("A").is_ok());
        assert!(validate_worktree_name("1").is_ok());
    }

    #[test]
    fn test_validate_worktree_name_invalid() {
        assert!(validate_worktree_name("").is_err());
        assert!(validate_worktree_name("-test").is_err());
        assert!(validate_worktree_name("_test").is_err());
        assert!(validate_worktree_name("test name").is_err());
        assert!(validate_worktree_name("test.name").is_err());
        assert!(validate_worktree_name("test/name").is_err());
        assert!(validate_worktree_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn test_worktree_info_serialization() {
        let info = WorktreeInfo {
            name: "test".to_string(),
            branch: "hypercode/test".to_string(),
            base_branch: "main".to_string(),
            base_commit: "abc123".to_string(),
            repo_root: PathBuf::from("/tmp/repo"),
            worktree_path: PathBuf::from("/tmp/repo/.git/hypercode-worktrees/test"),
        };
        let json = serde_json::to_string(&info).unwrap();
        let restored: WorktreeInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(info, restored);
    }

    #[test]
    fn test_worktree_lifecycle_in_temp_git_repo() {
        use std::fs;

        // Create temp directory and initialize git repo
        let tmp = tempfile::TempDir::new().unwrap();
        let repo_path = tmp.path();

        // Initialize git repo
        git_output(repo_path, &["init", "-b", "main"]).unwrap();
        git_output(repo_path, &["config", "user.name", "Test"]).unwrap();
        git_output(repo_path, &["config", "user.email", "test@test.com"]).unwrap();

        // Create initial commit
        let readme = repo_path.join("README.md");
        fs::write(&readme, "# Test Repo\n").unwrap();
        git_output(repo_path, &["add", "README.md"]).unwrap();
        git_output(repo_path, &["commit", "-m", "Initial commit"]).unwrap();

        // Create worktree
        let manager = WorktreeManager::create(repo_path, "test-wt").unwrap();
        assert!(manager.info.worktree_path.exists());
        assert_eq!(manager.info.name, "test-wt");
        assert_eq!(manager.info.branch, "hypercode/test-wt");

        // Test confined_tool_context
        let base_ctx = crate::tool::ToolContext::new(repo_path);
        let confined = manager.confined_tool_context(&base_ctx);
        assert_eq!(confined.workspace_root, manager.info.worktree_path);

        // Resolve a file inside the worktree
        let inner_file = manager.info.worktree_path.join("inner.txt");
        fs::write(&inner_file, "content").unwrap();
        let resolved = confined.resolve_path("inner.txt").unwrap();
        assert_eq!(resolved, inner_file);

        // Test that ../outside is rejected
        let outside = confined.resolve_path("../outside.txt");
        assert!(outside.is_err());

        // Modify a file and check diff_summary
        let modified_file = manager.info.worktree_path.join("README.md");
        fs::write(&modified_file, "# Modified\n").unwrap();
        let diff_summary = manager.diff_summary().unwrap();
        assert!(diff_summary.contains("README.md") || diff_summary.contains("1 file"));

        // Test status
        let status = manager.status().unwrap();
        assert!(status.active);
        assert!(status.info.is_some());
        assert!(status.dirty_files > 0);

        // Test diff_full
        let diff_full = manager.diff_full().unwrap();
        assert!(diff_full.contains("Modified") || diff_full.contains("README"));

        // Merge into base
        let merge_result = manager.merge_into_base().unwrap();
        assert!(!merge_result.is_empty());

        // Verify merge happened
        let base_readme = fs::read_to_string(repo_path.join("README.md")).unwrap();
        assert!(base_readme.contains("Modified"));

        // Create another worktree and test cleanup
        let manager2 = WorktreeManager::create(repo_path, "test-wt2").unwrap();
        let wt_path = manager2.info.worktree_path.clone();
        let _branch = manager2.info.branch.clone();
        manager2.cleanup(true).unwrap();
        assert!(!wt_path.exists());
    }

    #[test]
    fn test_commit_if_dirty_commits_when_dirty() {
        use std::fs;

        let tmp = tempfile::TempDir::new().unwrap();
        let repo_path = tmp.path();
        git_output(repo_path, &["init", "-b", "main"]).unwrap();
        git_output(repo_path, &["config", "user.name", "Test"]).unwrap();
        git_output(repo_path, &["config", "user.email", "test@test.com"]).unwrap();
        let readme = repo_path.join("README.md");
        fs::write(&readme, "# Test\n").unwrap();
        git_output(repo_path, &["add", "README.md"]).unwrap();
        git_output(repo_path, &["commit", "-m", "Initial"]).unwrap();

        let manager = WorktreeManager::create(repo_path, "dirty-test").unwrap();
        // Clean worktree: no commit
        let committed = manager.commit_if_dirty("should not commit").unwrap();
        assert!(!committed);

        // Make it dirty
        let file = manager.info.worktree_path.join("new.txt");
        fs::write(&file, "hello").unwrap();
        let committed = manager.commit_if_dirty("hypercode subagent: test").unwrap();
        assert!(committed);

        // Now clean again
        let committed = manager.commit_if_dirty("should not commit again").unwrap();
        assert!(!committed);

        manager.cleanup(true).unwrap();
    }
}
