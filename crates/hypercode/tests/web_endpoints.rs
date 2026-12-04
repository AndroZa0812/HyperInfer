//! Integration tests for worktree, gates, and workflows functionality.

use std::collections::HashMap;
use std::fs;

use hypercode::gates::{load_gates_from_workspace, run_all_gates};
use hypercode::workflows::{discover_workflows, find_workflow, render_workflow};
use hypercode::worktree::WorktreeManager;

fn git_cmd(path: &std::path::Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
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
    cmd.current_dir(path);
    cmd
}

fn setup_test_workspace() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_path_buf();

    // Initialize git repo (clear git env vars so tests are isolated even when
    // invoked from a git hook like lefthook pre-commit).
    git_cmd(&workspace)
        .args(["init", "-b", "main"])
        .output()
        .unwrap();
    git_cmd(&workspace)
        .args(["config", "user.email", "test@example.com"])
        .output()
        .unwrap();
    git_cmd(&workspace)
        .args(["config", "user.name", "Test User"])
        .output()
        .unwrap();

    // Create initial commit
    fs::write(workspace.join("README.md"), "# Test\n").unwrap();
    git_cmd(&workspace).args(["add", "."]).output().unwrap();
    git_cmd(&workspace)
        .args(["commit", "--no-verify", "-m", "Initial commit"])
        .output()
        .unwrap();

    tmp
}

#[tokio::test]
async fn test_worktree_create_and_list() {
    let tmp = setup_test_workspace();
    let workspace = tmp.path().to_path_buf();

    // Create worktree
    let wt = WorktreeManager::create(&workspace, "test-wt").unwrap();
    let info = wt.info();
    assert_eq!(info.name, "test-wt");
    assert!(info.worktree_path.exists());

    // Cleanup
    wt.cleanup(true).unwrap();
    assert!(!info.worktree_path.exists());
}

#[tokio::test]
async fn test_worktree_diff() {
    let tmp = setup_test_workspace();
    let workspace = tmp.path().to_path_buf();

    // Create worktree and make a change
    let wt = WorktreeManager::create(&workspace, "diff-wt").unwrap();
    let wt_path = wt.info().worktree_path.clone();
    fs::write(wt_path.join("new-file.txt"), "new content").unwrap();
    // Stage the file so it shows in git diff
    git_cmd(&wt_path).args(["add", "."]).output().unwrap();

    // Get diff
    let diff = wt.diff_full().unwrap();
    // Diff should show the new file
    assert!(
        diff.contains("new-file.txt") || diff.contains("new content"),
        "Diff should contain new file info: {}",
        diff
    );

    // Cleanup
    wt.cleanup(true).unwrap();
}

#[tokio::test]
async fn test_worktree_merge() {
    let tmp = setup_test_workspace();
    let workspace = tmp.path().to_path_buf();

    // Create worktree and make a change
    let wt = WorktreeManager::create(&workspace, "merge-wt").unwrap();
    let wt_path = wt.info().worktree_path.clone();
    fs::write(wt_path.join("merge-file.txt"), "merge content").unwrap();
    git_cmd(&wt_path).args(["add", "."]).output().unwrap();
    git_cmd(&wt_path)
        .args(["commit", "--no-verify", "-m", "Add merge file"])
        .output()
        .unwrap();

    // Merge
    let result = wt.merge_into_base().unwrap();
    assert!(
        result.contains("Fast-forward") || result.contains("Already up to date"),
        "Merge result: {}",
        result
    );

    // Cleanup
    wt.cleanup(true).unwrap();
}

#[tokio::test]
async fn test_gates_load_and_run() {
    let tmp = setup_test_workspace();
    let workspace = tmp.path().to_path_buf();

    // Create .hypercode directory with a test gate
    let hypercode_dir = workspace.join(".hypercode");
    fs::create_dir_all(&hypercode_dir).unwrap();
    fs::write(
        hypercode_dir.join("gates.toml"),
        r#"[[gates]]
name = "test-gate"
command = "echo hello"
timeout_secs = 10
"#,
    )
    .unwrap();

    // Load gates
    let gates = load_gates_from_workspace(&workspace);
    assert_eq!(gates.len(), 1);
    assert_eq!(gates[0].name, "test-gate");

    // Run gates
    let results = run_all_gates(&workspace, &gates).await;
    assert_eq!(results.len(), 1);
    assert!(results[0].passed);
    assert_eq!(results[0].name, "test-gate");
}

#[tokio::test]
async fn test_workflows_discover_and_render() {
    let tmp = setup_test_workspace();
    let workspace = tmp.path().to_path_buf();

    // Create .hypercode directory with a test workflow (TOML format)
    let hypercode_dir = workspace.join(".hypercode");
    fs::create_dir_all(&hypercode_dir).unwrap();
    let workflows_dir = hypercode_dir.join("workflows");
    fs::create_dir_all(&workflows_dir).unwrap();
    fs::write(
        workflows_dir.join("test-workflow.toml"),
        r#"name = "test-workflow"
description = "A test workflow"
prompt = "Fix the bug in {{target}}."
[[params]]
name = "target"
description = "Target branch"
required = true
"#,
    )
    .unwrap();

    // Discover workflows
    let workflows = discover_workflows(&workspace);
    assert_eq!(workflows.len(), 1);
    assert_eq!(workflows[0].name, "test-workflow");

    // Find and render workflow
    let template = find_workflow(&workspace, "test-workflow").unwrap();
    let params = HashMap::from([("target".to_string(), "main".to_string())]);
    let rendered = render_workflow(&template, &params).unwrap();
    assert!(rendered.contains("Fix the bug in main."));
}

#[tokio::test]
async fn test_worktree_cleanup() {
    let tmp = setup_test_workspace();
    let workspace = tmp.path().to_path_buf();

    // Create worktree
    let wt = WorktreeManager::create(&workspace, "cleanup-wt").unwrap();
    let wt_path = wt.info().worktree_path.clone();

    // Cleanup
    wt.cleanup(true).unwrap();
    assert!(!wt_path.exists());
}
