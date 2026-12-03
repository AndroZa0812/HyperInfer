//! Project initialization: inspect workspace, detect stacks, generate AGENTS.md.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub struct InitResult {
    pub path: PathBuf,
    pub created: bool,
    pub detected_stacks: Vec<String>,
    pub commands: Vec<String>,
}

pub fn generate_project_instructions(workspace: &Path, force: bool) -> io::Result<InitResult> {
    let stacks = detect_stacks(workspace);
    let commands = detect_commands(workspace, &stacks);

    let target = if workspace.join("HYPERCODE.md").exists() && !workspace.join("AGENTS.md").exists()
    {
        workspace.join("HYPERCODE.md")
    } else {
        workspace.join("AGENTS.md")
    };

    let created = !target.exists();
    let content = build_instructions(&stacks, &commands);

    if created || force {
        fs::write(&target, content)?;
    } else {
        update_managed_section(&target, &content)?;
    }

    Ok(InitResult {
        path: target,
        created,
        detected_stacks: stacks,
        commands,
    })
}

fn detect_stacks(workspace: &Path) -> Vec<String> {
    let mut stacks = Vec::new();
    if workspace.join("Cargo.toml").exists() {
        stacks.push("Rust".to_string());
    }
    if workspace.join("package.json").exists() {
        let pm = detect_package_manager(workspace);
        stacks.push(format!("Node.js ({})", pm));
        if workspace.join("svelte.config.js").exists()
            || workspace.join("svelte.config.ts").exists()
        {
            stacks.push("SvelteKit".to_string());
        }
    }
    if workspace.join("pyproject.toml").exists() || workspace.join("requirements.txt").exists() {
        if workspace.join("uv.lock").exists() {
            stacks.push("Python (uv)".to_string());
        } else {
            stacks.push("Python".to_string());
        }
    }
    if workspace.join("go.mod").exists() {
        stacks.push("Go".to_string());
    }
    stacks
}

fn detect_package_manager(workspace: &Path) -> String {
    if workspace.join("bun.lock").exists() || workspace.join("bun.lockb").exists() {
        "bun".to_string()
    } else if workspace.join("pnpm-lock.yaml").exists() {
        "pnpm".to_string()
    } else if workspace.join("yarn.lock").exists() {
        "yarn".to_string()
    } else {
        "npm".to_string()
    }
}

fn detect_commands(workspace: &Path, stacks: &[String]) -> Vec<String> {
    let mut commands = Vec::new();
    for stack in stacks {
        if stack.starts_with("Rust") {
            commands.push("cargo test".to_string());
            commands.push("cargo clippy --all-targets -- -D warnings".to_string());
            commands.push("cargo fmt -- --check".to_string());
        } else if stack.starts_with("Node.js") {
            let pm = detect_package_manager(workspace);
            commands.push(format!("{} test", pm));
            commands.push(format!("{} build", pm));
            commands.push(format!("{} lint", pm));
        } else if stack.starts_with("Python") {
            if stack.contains("uv") {
                commands.push("uv run pytest".to_string());
                commands.push("uv run ruff check .".to_string());
            } else {
                commands.push("pytest".to_string());
                commands.push("ruff check .".to_string());
            }
        } else if stack.starts_with("Go") {
            commands.push("go test ./...".to_string());
            commands.push("go vet ./...".to_string());
        }
    }
    commands
}

fn build_instructions(stacks: &[String], commands: &[String]) -> String {
    let mut content = String::from("# Project Instructions\n\n<!-- hypercode:init -->\n\n");
    content.push_str("## Detected Stacks\n\n");
    for stack in stacks {
        content.push_str(&format!("- {}\n", stack));
    }
    content.push_str("\n## Build / Test / Lint Commands\n\n");
    for cmd in commands {
        content.push_str(&format!("```bash\n{}\n```\n\n", cmd));
    }
    content.push_str("<!-- /hypercode:init -->\n");
    content
}

fn update_managed_section(path: &Path, new_content: &str) -> io::Result<()> {
    let existing = fs::read_to_string(path)?;
    let start_marker = "<!-- hypercode:init -->";
    let end_marker = "<!-- /hypercode:init -->";
    if let Some(start) = existing.find(start_marker) {
        if let Some(end) = existing[start..].find(end_marker) {
            let end = start + end + end_marker.len();
            let before = &existing[..start];
            let after = &existing[end..];
            let new_section = &new_content[start_marker.len()..];
            let new_section = new_section.trim_end_matches(end_marker).trim_end();
            fs::write(path, format!("{}{}{}\n", before, new_section, after))?;
            return Ok(());
        }
    }
    fs::write(path, format!("{}\n{}", existing, new_content))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn create_workspace(files: &[(&str, &str)]) -> TempDir {
        let dir = TempDir::new().unwrap();
        for (name, content) in files {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).ok();
            }
            fs::write(path, content).unwrap();
        }
        dir
    }

    #[test]
    fn test_detect_rust_stack() {
        let dir = create_workspace(&[("Cargo.toml", "[package]\nname = \"test\"")]);
        let stacks = detect_stacks(dir.path());
        assert!(stacks.contains(&"Rust".to_string()));
    }

    #[test]
    fn test_detect_bun_sveltekit_stack() {
        let dir = create_workspace(&[
            ("package.json", "{}"),
            ("bun.lock", ""),
            ("svelte.config.js", "export default {};"),
        ]);
        let stacks = detect_stacks(dir.path());
        assert!(stacks.contains(&"Node.js (bun)".to_string()));
        assert!(stacks.contains(&"SvelteKit".to_string()));
    }

    #[test]
    fn test_detect_python_uv_stack() {
        let dir = create_workspace(&[
            ("pyproject.toml", "[project]\nname = \"test\""),
            ("uv.lock", ""),
        ]);
        let stacks = detect_stacks(dir.path());
        assert!(stacks.contains(&"Python (uv)".to_string()));
    }

    #[test]
    fn test_detect_go_stack() {
        let dir = create_workspace(&[("go.mod", "module test")]);
        let stacks = detect_stacks(dir.path());
        assert!(stacks.contains(&"Go".to_string()));
    }

    #[test]
    fn test_rust_commands() {
        let dir = create_workspace(&[("Cargo.toml", "[package]\nname = \"test\"")]);
        let stacks = detect_stacks(dir.path());
        let commands = detect_commands(dir.path(), &stacks);
        assert!(commands.contains(&"cargo test".to_string()));
        assert!(commands.contains(&"cargo clippy --all-targets -- -D warnings".to_string()));
    }

    #[test]
    fn test_go_commands() {
        let dir = create_workspace(&[("go.mod", "module test")]);
        let stacks = detect_stacks(dir.path());
        let commands = detect_commands(dir.path(), &stacks);
        assert!(commands.contains(&"go test ./...".to_string()));
        assert!(commands.contains(&"go vet ./...".to_string()));
    }

    #[test]
    fn test_init_creates_agents_md() {
        let dir = create_workspace(&[("Cargo.toml", "[package]\nname = \"test\"")]);
        let result = generate_project_instructions(dir.path(), false).unwrap();
        assert!(result.created);
        assert!(result.path.exists());
        let content = fs::read_to_string(&result.path).unwrap();
        assert!(content.contains("Rust"));
        assert!(content.contains("cargo test"));
    }

    #[test]
    fn test_init_idempotent_update() {
        let dir = create_workspace(&[("Cargo.toml", "[package]\nname = \"test\"")]);
        generate_project_instructions(dir.path(), false).unwrap();
        let result = generate_project_instructions(dir.path(), false).unwrap();
        assert!(!result.created);
        let content = fs::read_to_string(&result.path).unwrap();
        assert!(content.contains("Rust"));
    }

    #[test]
    fn test_init_force_overwrites() {
        let dir = create_workspace(&[("Cargo.toml", "[package]\nname = \"test\"")]);
        generate_project_instructions(dir.path(), false).unwrap();
        let result = generate_project_instructions(dir.path(), true).unwrap();
        assert!(result.path.exists());
    }
}
