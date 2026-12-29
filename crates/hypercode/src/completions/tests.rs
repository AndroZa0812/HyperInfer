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
        current_model: None,
        max_results: 0,
    }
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
fn effort_completion_is_provider_aware() {
    let mut c = ctx();
    c.current_model = Some("gemini-2.5-pro".into());
    let labels: Vec<String> = complete("/effort ", 8, &c)
        .into_iter()
        .map(|x| x.label)
        .collect();
    assert!(labels.contains(&"minimal".to_string()), "got: {labels:?}");
    assert!(labels.contains(&"default".to_string()), "got: {labels:?}");
    assert!(!labels.contains(&"max".to_string()), "got: {labels:?}");

    c.current_model = Some("claude-sonnet-4".into());
    let labels: Vec<String> = complete("/effort ", 8, &c)
        .into_iter()
        .map(|x| x.label)
        .collect();
    assert!(labels.contains(&"max".to_string()), "got: {labels:?}");
    assert!(!labels.contains(&"minimal".to_string()), "got: {labels:?}");

    c.current_model = Some("gpt-5".into());
    let labels: Vec<String> = complete("/effort ", 8, &c)
        .into_iter()
        .map(|x| x.label)
        .collect();
    assert!(labels.contains(&"xhigh".to_string()), "got: {labels:?}");
    assert!(!labels.contains(&"max".to_string()), "got: {labels:?}");
    assert!(!labels.contains(&"minimal".to_string()), "got: {labels:?}");

    let keys: Vec<String> = complete("/config set ", 12, &c)
        .into_iter()
        .map(|x| x.label)
        .collect();
    assert!(keys.contains(&"effort".to_string()), "got: {keys:?}");
    let vals: Vec<String> = complete("/config set effort ", 20, &c)
        .into_iter()
        .map(|x| x.label)
        .collect();
    assert!(vals.contains(&"xhigh".to_string()), "got: {vals:?}");
    assert!(!vals.contains(&"max".to_string()), "got: {vals:?}");
}

#[test]
fn update_command_completes_flags() {
    let results = complete("/update --", "/update --".chars().count(), &ctx());
    let labels: Vec<&str> = results.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"--check"), "got: {labels:?}");
    assert!(labels.contains(&"--yes"), "got: {labels:?}");
    assert!(labels.contains(&"--version"), "got: {labels:?}");
}
