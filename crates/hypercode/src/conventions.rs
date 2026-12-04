//! `.hypercode/` workspace conventions: instructions, skills, agents, hooks.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Bundled reference documentation for all `.hypercode/` conventions.
pub const HYPERCODE_CONVENTIONS_DOCS: &str = r#"# .hypercode/ Workspace Conventions

HyperCode reads workspace conventions from the `.hypercode/` directory.

## .hypercode/instructions.md
Always-on repository rules. Loaded into the system prompt for every session.

## .hypercode/skills/<name>.md
Reusable skills with YAML frontmatter:
```yaml
---
name: my-skill
description: What this skill does
---
```
Followed by markdown body with instructions. Load via `load_skill("my-skill")`.

## .hypercode/agents/<name>.md
Custom agent profiles with YAML frontmatter:
```yaml
---
name: reviewer
description: Code review specialist
model: claude-sonnet-4-20250514
allowed_tools:
  - read_file
  - grep
---
```
Followed by the agent's system prompt body.

## .hypercode/hooks/<name>.toml
Event-driven hooks:
```toml
event = "post_edit"
command = "cargo fmt --check"
matcher = "*.rs"  # optional glob
```

## .hypercode/workflows/<name>.toml
Parameterized workflow templates:
```toml
name = "code-review"
description = "Review a PR"
[[params]]
name = "pr_number"
required = true
prompt = "Review PR {{pr_number}}..."
```

## .hypercode/gates.toml
Verification gates run before commits:
```toml
[[gates]]
name = "tests"
command = "cargo test"
timeout_secs = 300
```
"#;

/// Parsed YAML frontmatter from a markdown file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frontmatter {
    pub fields: HashMap<String, String>,
    pub allowed_tools: Vec<String>,
    pub body: String,
}

/// Descriptor for a discovered skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDescriptor {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub body: String,
}

/// Descriptor for a discovered agent profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfileDescriptor {
    pub name: String,
    pub description: String,
    pub model: Option<String>,
    pub allowed_tools: Vec<String>,
    pub path: PathBuf,
    pub prompt: String,
}

/// Descriptor for a discovered hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDescriptor {
    pub name: String,
    pub event: String,
    pub command: String,
    pub matcher: Option<String>,
    pub path: PathBuf,
}

/// All discovered `.hypercode/` conventions for a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HypercodeConventions {
    pub instructions: Option<String>,
    pub skills: Vec<SkillDescriptor>,
    pub agents: Vec<AgentProfileDescriptor>,
    pub hooks: Vec<HookDescriptor>,
}

/// Parse YAML frontmatter from a markdown document.
pub fn parse_frontmatter(raw: &str) -> Frontmatter {
    let mut fields = HashMap::new();
    let mut allowed_tools = Vec::new();
    let mut body_lines = Vec::new();
    let mut in_frontmatter = false;
    let mut frontmatter_closed = false;
    let mut current_list_key = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "---" {
            if !in_frontmatter {
                in_frontmatter = true;
                continue;
            } else {
                frontmatter_closed = true;
                continue;
            }
        }
        if in_frontmatter && !frontmatter_closed {
            if let Some(key) = current_list_key.as_ref() {
                if let Some(stripped) = trimmed.strip_prefix("- ") {
                    let item = stripped.trim().to_string();
                    if key == "allowed_tools" {
                        allowed_tools.push(item);
                    }
                    continue;
                }
            }
            current_list_key = None;
            if let Some(colon_pos) = trimmed.find(':') {
                let key = trimmed[..colon_pos].trim().to_string();
                let value = trimmed[colon_pos + 1..].trim().to_string();
                if value.is_empty() {
                    current_list_key = Some(key);
                } else {
                    fields.insert(key, value);
                }
            }
        } else if frontmatter_closed || !in_frontmatter {
            body_lines.push(line);
        }
    }

    let body = body_lines.join("\n").trim().to_string();
    Frontmatter {
        fields,
        allowed_tools,
        body,
    }
}

fn read_file_if_exists(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn list_dir_files(dir: &Path) -> Vec<PathBuf> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect(),
        Err(_) => Vec::new(),
    }
}

impl HypercodeConventions {
    /// Discover all `.hypercode/` conventions in the workspace.
    pub fn discover(workspace_root: &Path) -> Self {
        let hypercode_dir = workspace_root.join(".hypercode");
        let instructions_path = hypercode_dir.join("instructions.md");
        let instructions = read_file_if_exists(&instructions_path);

        let mut skills = Vec::new();
        let skills_dir = hypercode_dir.join("skills");
        if skills_dir.is_dir() {
            let mut skill_files = list_dir_files(&skills_dir);
            skill_files.sort();
            for path in skill_files {
                if let Some(raw) = read_file_if_exists(&path) {
                    let fm = parse_frontmatter(&raw);
                    let name = fm.fields.get("name").cloned().unwrap_or_else(|| {
                        path.file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default()
                    });
                    let description = fm.fields.get("description").cloned().unwrap_or_default();
                    skills.push(SkillDescriptor {
                        name,
                        description,
                        path: path.clone(),
                        body: fm.body,
                    });
                }
            }
        }

        let mut agents = Vec::new();
        let agents_dir = hypercode_dir.join("agents");
        if agents_dir.is_dir() {
            let mut agent_files = list_dir_files(&agents_dir);
            agent_files.sort();
            for path in agent_files {
                if let Some(raw) = read_file_if_exists(&path) {
                    let fm = parse_frontmatter(&raw);
                    let name = fm.fields.get("name").cloned().unwrap_or_else(|| {
                        path.file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default()
                    });
                    let description = fm.fields.get("description").cloned().unwrap_or_default();
                    let model = fm.fields.get("model").cloned();
                    agents.push(AgentProfileDescriptor {
                        name,
                        description,
                        model,
                        allowed_tools: fm.allowed_tools,
                        path: path.clone(),
                        prompt: fm.body,
                    });
                }
            }
        }

        let mut hooks = Vec::new();
        let hooks_dir = hypercode_dir.join("hooks");
        if hooks_dir.is_dir() {
            let mut hook_files = list_dir_files(&hooks_dir);
            hook_files.sort();
            for path in hook_files {
                if let Some(raw) = read_file_if_exists(&path) {
                    let hook = if path.extension().and_then(|e| e.to_str()) == Some("toml") {
                        toml::from_str::<serde_json::Value>(&raw).ok()
                    } else {
                        serde_json::from_str::<serde_json::Value>(&raw).ok()
                    };
                    if let Some(hook) = hook {
                        let name = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let event = hook
                            .get("event")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let command = hook
                            .get("command")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let matcher = hook
                            .get("matcher")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        hooks.push(HookDescriptor {
                            name,
                            event,
                            command,
                            matcher,
                            path: path.clone(),
                        });
                    }
                }
            }
        }

        Self {
            instructions,
            skills,
            agents,
            hooks,
        }
    }
}

/// Load a skill by name. Returns the built-in conventions doc for "hypercode-conventions".
pub fn load_skill(workspace_root: &Path, name: &str) -> Option<SkillDescriptor> {
    if name == "hypercode-conventions" {
        return Some(SkillDescriptor {
            name: "hypercode-conventions".to_string(),
            description: "Reference documentation for .hypercode/ workspace conventions"
                .to_string(),
            path: PathBuf::from("built-in"),
            body: HYPERCODE_CONVENTIONS_DOCS.to_string(),
        });
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    let conventions = HypercodeConventions::discover(workspace_root);
    conventions.skills.into_iter().find(|s| s.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_parse_frontmatter_basic() {
        let raw = "---\nname: test\ndescription: A test skill\n---\n\nBody content here.";
        let fm = parse_frontmatter(raw);
        assert_eq!(fm.fields.get("name"), Some(&"test".to_string()));
        assert_eq!(
            fm.fields.get("description"),
            Some(&"A test skill".to_string())
        );
        assert_eq!(fm.body, "Body content here.");
    }

    #[test]
    fn test_parse_frontmatter_allowed_tools() {
        let raw =
            "---\nname: reviewer\nallowed_tools:\n  - read_file\n  - grep\n---\n\nPrompt body.";
        let fm = parse_frontmatter(raw);
        assert_eq!(fm.allowed_tools, vec!["read_file", "grep"]);
        assert_eq!(fm.body, "Prompt body.");
    }

    #[test]
    fn test_parse_frontmatter_no_frontmatter() {
        let raw = "Just plain markdown content.";
        let fm = parse_frontmatter(raw);
        assert!(fm.fields.is_empty());
        assert_eq!(fm.body, "Just plain markdown content.");
    }

    #[test]
    fn test_discover_instructions() {
        let tmp = TempDir::new().unwrap();
        let hypercode_dir = tmp.path().join(".hypercode");
        fs::create_dir_all(&hypercode_dir).unwrap();
        fs::write(
            hypercode_dir.join("instructions.md"),
            "Always run tests before committing.",
        )
        .unwrap();

        let conventions = HypercodeConventions::discover(tmp.path());
        assert!(conventions.instructions.is_some());
        assert_eq!(
            conventions.instructions.as_deref(),
            Some("Always run tests before committing.")
        );
    }

    #[test]
    fn test_discover_skills() {
        let tmp = TempDir::new().unwrap();
        let skills_dir = tmp.path().join(".hypercode/skills");
        fs::create_dir_all(&skills_dir).unwrap();
        fs::write(
            skills_dir.join("testing.md"),
            "---\nname: testing\ndescription: Testing skill\n---\n\nRun tests.",
        )
        .unwrap();

        let conventions = HypercodeConventions::discover(tmp.path());
        assert_eq!(conventions.skills.len(), 1);
        assert_eq!(conventions.skills[0].name, "testing");
        assert_eq!(conventions.skills[0].description, "Testing skill");
        assert_eq!(conventions.skills[0].body, "Run tests.");
    }

    #[test]
    fn test_discover_agents() {
        let tmp = TempDir::new().unwrap();
        let agents_dir = tmp.path().join(".hypercode/agents");
        fs::create_dir_all(&agents_dir).unwrap();
        fs::write(
            agents_dir.join("reviewer.md"),
            "---\nname: reviewer\ndescription: Code reviewer\nmodel: claude-sonnet-4-20250514\nallowed_tools:\n  - read_file\n  - grep\n---\n\nReview code carefully.",
        )
        .unwrap();

        let conventions = HypercodeConventions::discover(tmp.path());
        assert_eq!(conventions.agents.len(), 1);
        assert_eq!(conventions.agents[0].name, "reviewer");
        assert_eq!(
            conventions.agents[0].model,
            Some("claude-sonnet-4-20250514".to_string())
        );
        assert_eq!(
            conventions.agents[0].allowed_tools,
            vec!["read_file", "grep"]
        );
        assert_eq!(conventions.agents[0].prompt, "Review code carefully.");
    }

    #[test]
    fn test_load_skill_builtin() {
        let tmp = TempDir::new().unwrap();
        let skill = load_skill(tmp.path(), "hypercode-conventions");
        assert!(skill.is_some());
        let skill = skill.unwrap();
        assert_eq!(skill.name, "hypercode-conventions");
        assert_eq!(skill.body, HYPERCODE_CONVENTIONS_DOCS);
    }

    #[test]
    fn test_load_skill_rejects_path_traversal() {
        let tmp = TempDir::new().unwrap();
        assert!(load_skill(tmp.path(), "../escape").is_none());
        assert!(load_skill(tmp.path(), "a/b").is_none());
        assert!(load_skill(tmp.path(), "a\\b").is_none());
    }

    #[test]
    fn test_load_skill_by_name() {
        let tmp = TempDir::new().unwrap();
        let skills_dir = tmp.path().join(".hypercode/skills");
        fs::create_dir_all(&skills_dir).unwrap();
        fs::write(
            skills_dir.join("my-skill.md"),
            "---\nname: my-skill\ndescription: Custom skill\n---\n\nSkill body.",
        )
        .unwrap();

        let skill = load_skill(tmp.path(), "my-skill");
        assert!(skill.is_some());
        assert_eq!(skill.unwrap().name, "my-skill");
    }
}
