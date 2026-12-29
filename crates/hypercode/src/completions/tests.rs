use super::*;
use crate::commands::SLASH_COMMANDS;
use std::fs;
use tempfile::TempDir;

fn ctx() -> CompletionContext {
    CompletionContext {
        workspace_root: None,
        models: vec!["gpt-4".into(), "claude-3".into()],
        mcp_servers: vec!["fs".into(), "web".into()],
        skills: Vec::new(),
        sessions: Vec::new(),
        max_results: 0,
    }
}

#[test]
fn resume_completes_by_title_and_multiword_keywords() {
    let mut c = ctx();
    c.sessions = vec![
        SessionCompletion {
            id_prefix: "aaaa1111".into(),
            title: "Fix ACP v2 MCP server auto_load".into(),
            meta: "aaaa1111 · 2026-12-28 15:00 · 8 msgs".into(),
        },
        SessionCompletion {
            id_prefix: "bbbb2222".into(),
            title: "Plan and execute global checklist".into(),
            meta: "bbbb2222 · 2026-12-28 14:00 · 14 msgs".into(),
        },
        SessionCompletion {
            id_prefix: "cccc3333".into(),
            title: "Refactor status bar layout".into(),
            meta: "cccc3333 · 2026-12-28 12:00 · 4 msgs".into(),
        },
    ];

    // Empty query lists newest first with title labels and id_prefix values
    let all = complete("/resume ", "/resume ".chars().count(), &c);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].label, "Fix ACP v2 MCP server auto_load");
    assert_eq!(all[0].value, "aaaa1111");
    assert_eq!(all[1].value, "bbbb2222");

    // Multi-word keyword search across title
    let filtered = complete("/resume acp mcp", "/resume acp mcp".chars().count(), &c);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].value, "aaaa1111");
    assert_eq!(filtered[0].replace_start, "/resume ".chars().count());
    assert_eq!(filtered[0].replace_end, "/resume acp mcp".chars().count());
}

#[test]
fn skills_and_docs_complete_skill_names() {
    let mut c = ctx();
    c.skills = vec![
        "hypercode-setup".into(),
        "migrate-from-cursor".into(),
        "create-hypercode-skill".into(),
    ];

    let skills_cands = complete("/skills mi", "/skills mi".chars().count(), &c);
    assert!(
        skills_cands
            .iter()
            .any(|x| x.label == "migrate-from-cursor"),
        "got: {:?}",
        skills_cands
    );

    let docs_cands = complete("/docs migrate", "/docs migrate".chars().count(), &c);
    assert!(docs_cands.iter().any(|x| x.label == "migrate-from-cursor"));
}

#[test]
fn slash_returns_all_commands() {
    let results = complete("/", 1, &ctx());
    assert_eq!(results.len(), SLASH_COMMANDS.len());
}

#[test]
fn slash_prefix_fuzzy_and_alias_match() {
    let prefix = complete("/mo", 3, &ctx());
    let model = prefix.iter().find(|c| c.label == "/model");
    assert!(model.is_some());
    assert_eq!(model.unwrap().value, "/model ");

    let fuzzy = complete("/cmp", 4, &ctx());
    assert!(fuzzy.iter().any(|c| c.label == "/compact"));

    let alias = complete("/h", 2, &ctx());
    assert!(alias.iter().any(|c| c.label == "/help"));
}

#[test]
fn model_subcommand_completion() {
    let results = complete("/model ", 7, &ctx());
    let labels: Vec<&str> = results.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"list"));
    assert!(labels.contains(&"refresh"));
    assert!(labels.contains(&"editor"));
    assert!(labels.contains(&"compaction"));
    assert!(labels.contains(&"gpt-4"));
    let gpt = results.iter().find(|c| c.label == "gpt-4").unwrap();
    assert_eq!(gpt.kind, CompletionKind::Model);
}

#[test]
fn model_editor_completion() {
    let results = complete("/model editor ", 14, &ctx());
    let labels: Vec<&str> = results.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"gpt-4"));
    assert!(labels.contains(&"none"));
    assert!(labels.contains(&"clear"));
}

#[test]
fn approval_mode_completion() {
    let results = complete("/approval au", 12, &ctx());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].value, "auto");
    assert_eq!(results[0].replace_start, 10);
    assert_eq!(results[0].replace_end, 12);
}

#[test]
fn config_set_completion() {
    let keys = complete("/config set ", 12, &ctx());
    let labels: Vec<&str> = keys.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"default_model"));
    assert!(labels.contains(&"approval_mode"));

    let modes = complete("/config set approval_mode ", 26, &ctx());
    let mode_labels: Vec<&str> = modes.iter().map(|c| c.label.as_str()).collect();
    assert!(mode_labels.contains(&"auto"));
    assert!(mode_labels.contains(&"ask"));
}

#[test]
fn mcp_subcommand_completion() {
    let results = complete("/mcp ", 5, &ctx());
    let labels: Vec<&str> = results.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"list"));
    assert!(labels.contains(&"add"));
    assert!(labels.contains(&"enable"));
    assert!(labels.contains(&"tools"));
    assert!(labels.contains(&"status"));
    assert!(labels.contains(&"reload"));

    let servers = complete("/mcp enable ", 12, &ctx());
    let server_labels: Vec<&str> = servers.iter().map(|c| c.label.as_str()).collect();
    assert!(server_labels.contains(&"fs"));
    assert!(server_labels.contains(&"web"));
}

#[test]
fn at_path_returns_files_and_dirs() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
    fs::create_dir(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/lib.rs"), "").unwrap();

    let mut c = ctx();
    c.workspace_root = Some(tmp.path().to_path_buf());

    let results = complete("@", 1, &c);
    let labels: Vec<&str> = results.iter().map(|r| r.label.as_str()).collect();
    assert!(labels.contains(&"main.rs"));
    assert!(labels.contains(&"src/"));
    assert!(labels.contains(&"src/lib.rs"));

    let main = results.iter().find(|r| r.label == "main.rs").unwrap();
    assert_eq!(main.kind, CompletionKind::File);
    let src = results.iter().find(|r| r.label == "src/").unwrap();
    assert_eq!(src.kind, CompletionKind::Directory);
}

#[test]
fn at_path_midline_replacement() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/main.rs"), "").unwrap();

    let mut c = ctx();
    c.workspace_root = Some(tmp.path().to_path_buf());

    let input = "explain @src/ma please";
    let results = complete(input, 15, &c);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].replace_start, 8);
    assert_eq!(results[0].replace_end, 15);

    let (new_input, _) = apply_completion(input, &results[0]);
    assert_eq!(new_input, "explain @src/main.rs please");
}

#[test]
fn at_path_gitignore_and_default_ignored() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("main.rs"), "").unwrap();
    fs::write(tmp.path().join("debug.log"), "").unwrap();
    fs::write(tmp.path().join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
    fs::create_dir(tmp.path().join("ignored_dir")).unwrap();
    fs::create_dir(tmp.path().join(".git")).unwrap();
    fs::create_dir(tmp.path().join("node_modules")).unwrap();
    fs::create_dir(tmp.path().join("target")).unwrap();

    let mut c = ctx();
    c.workspace_root = Some(tmp.path().to_path_buf());

    let results = complete("@", 1, &c);
    let labels: Vec<&str> = results.iter().map(|r| r.label.as_str()).collect();
    assert!(labels.contains(&"main.rs"));
    assert!(!labels.contains(&"debug.log"));
    assert!(!labels.contains(&"ignored_dir/"));
    assert!(!labels.contains(&".git/"));
    assert!(!labels.contains(&"node_modules/"));
    assert!(!labels.contains(&"target/"));
}

#[test]
fn at_path_traversal_protection() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("main.rs"), "").unwrap();

    let mut c = ctx();
    c.workspace_root = Some(tmp.path().to_path_buf());

    assert!(complete("@../", 4, &c).is_empty());
    assert!(complete("@/etc/passwd", 12, &c).is_empty());
    assert!(complete("@foo/../../bar", 14, &c).is_empty());
}

#[cfg(unix)]
#[test]
fn at_path_symlink_escape_protection() {
    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    fs::write(tmp.path().join("main.rs"), "").unwrap();
    fs::write(outside.path().join("secret.txt"), "").unwrap();

    std::os::unix::fs::symlink(outside.path(), tmp.path().join("link")).unwrap();

    let mut c = ctx();
    c.workspace_root = Some(tmp.path().to_path_buf());

    let results = complete("@", 1, &c);
    let labels: Vec<&str> = results.iter().map(|r| r.label.as_str()).collect();
    assert!(labels.contains(&"main.rs"));
    assert!(!labels.contains(&"link/"));
}

#[test]
fn apply_completion_utf8_safety() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/main.rs"), "").unwrap();

    let mut c = ctx();
    c.workspace_root = Some(tmp.path().to_path_buf());

    let input = "héllo @src/m";
    let results = complete(input, input.chars().count(), &c);
    assert!(!results.is_empty());

    let (new_input, new_cursor) = apply_completion(input, &results[0]);
    assert!(new_input.starts_with("héllo "));
    assert!(new_input.contains("@src/main.rs"));
    assert_eq!(new_cursor, new_input.chars().count());
}

#[test]
fn update_command_completes_flags() {
    let results = complete("/update --", "/update --".chars().count(), &ctx());
    let labels: Vec<&str> = results.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"--check"), "got: {labels:?}");
    assert!(labels.contains(&"--yes"), "got: {labels:?}");
    assert!(labels.contains(&"--version"), "got: {labels:?}");
}
