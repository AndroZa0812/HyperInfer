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

Skills can also live at the user level (`~/.hypercode/skills/<name>.md`),
applying across all projects. Resolution order for duplicate names:
project `.hypercode/skills/` > user `~/.hypercode/skills/` > built-in.

## Built-in skills
The binary bundles ready-to-use skills (always available, overridable by a
same-named project or user file):
- `hypercode-setup` — configure providers, local LLMs/gateway,
  instructions, hooks, gates, worktrees, and the WebUI
- `migrate-from-claude-code` — migrate CLAUDE.md, .claude/skills/,
  .claude/commands/, .mcp.json, and hooks
- `migrate-from-cursor` — migrate .cursorrules, .cursor/rules/*.mdc,
  and .cursor/mcp.json
- `migrate-from-agy-codex` — migrate Antigravity, Codex, and
  Windsurf/OpenCode configs
- `create-hypercode-skill` — author custom skills, workflows, hooks,
  and gates

Run `/skills` to list every available skill (with its source) or
`/skills <name>` to load one; Tab completes skill names.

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

## .hypercode/recipes/<name>.yaml
Portable YAML recipes with parameters, MCP servers, and sub-recipes:
```yaml
title: PR review
instructions: "Review {{pr}} focusing on {{focus}}"
parameters:
  - name: pr
    type: number
    required: true
  - name: focus
    type: enum
    values: [security, all]
    default: all
mcp_servers: [github]
sub_recipes:
  - recipe: lint.yaml
    parameters: { pr: "{{pr}}" }
```
Run with `hypercode run --recipe <path|name>` or `/recipe <name>`.

## .hypercode/gates.toml
Verification gates run before commits:
```toml
[[gates]]
name = "tests"
command = "cargo test"
timeout_secs = 300
```
"#;

/// A skill bundled with the hypercode binary.
pub struct BuiltinSkill {
    pub name: &'static str,
    pub description: &'static str,
    /// Raw markdown, including YAML frontmatter (`name`/`description`),
    /// except for `hypercode-conventions` which embeds the docs above.
    pub raw: &'static str,
}

/// Built-in skills: always available out of the box, overridable by a
/// same-named file in `.hypercode/skills/` (project) or
/// `~/.hypercode/skills/` (user).
pub static BUILTIN_SKILLS: &[BuiltinSkill] = &[
    BuiltinSkill {
        name: "hypercode-conventions",
        description: "Reference documentation for .hypercode/ workspace conventions",
        raw: HYPERCODE_CONVENTIONS_DOCS,
    },
    BuiltinSkill {
        name: "hypercode-setup",
        description: "Configure HyperCode providers, local LLMs and gateway, instructions, hooks, gates, worktrees, and the WebUI",
        raw: include_str!("skills/hypercode-setup.md"),
    },
    BuiltinSkill {
        name: "migrate-from-claude-code",
        description: "Migrate CLAUDE.md, .claude/skills/, .claude/commands/, .mcp.json, and hooks from Claude Code to HyperCode",
        raw: include_str!("skills/migrate-from-claude-code.md"),
    },
    BuiltinSkill {
        name: "migrate-from-cursor",
        description: "Migrate .cursorrules, .cursor/rules/*.mdc, and .cursor/mcp.json from Cursor to HyperCode",
        raw: include_str!("skills/migrate-from-cursor.md"),
    },
    BuiltinSkill {
        name: "migrate-from-agy-codex",
        description: "Migrate Antigravity (~/.gemini/config/skills/, ~/.agents/skills/, MCPs), Codex (AGENTS.md, .codex/), and Windsurf/OpenCode configs to HyperCode",
        raw: include_str!("skills/migrate-from-agy-codex.md"),
    },
    BuiltinSkill {
        name: "create-hypercode-skill",
        description: "Author custom HyperCode skills, workflows, hooks, and gates",
        raw: include_str!("skills/create-hypercode-skill.md"),
    },
    BuiltinSkill {
        name: "add-mcp",
        description: "Add, configure, and troubleshoot stdio and HTTP/SSE MCP servers in HyperCode (~/.hypercode/mcp.json and .hypercode/mcp.json)",
        raw: include_str!("skills/add-mcp.md"),
    },
];

/// Descriptors for every built-in skill, in registry order.
pub fn builtin_skill_descriptors() -> Vec<SkillDescriptor> {
    BUILTIN_SKILLS
        .iter()
        .map(|s| {
            let fm = parse_frontmatter(s.raw);
            let name = fm
                .fields
                .get("name")
                .cloned()
                .unwrap_or_else(|| s.name.to_string());
            let description = fm
                .fields
                .get("description")
                .cloned()
                .unwrap_or_else(|| s.description.to_string());
            SkillDescriptor {
                name,
                description,
                path: PathBuf::from("built-in"),
                body: fm.body,
            }
        })
        .collect()
}

/// Where a listed skill came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    Project,
    User,
    Builtin,
}

/// A skill together with the layer it was resolved from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillListing {
    pub skill: SkillDescriptor,
    pub source: SkillSource,
}

/// User-level hypercode directory (`$HOME/.hypercode`, Windows
/// `$USERPROFILE/.hypercode`).
pub fn user_hypercode_root() -> Option<PathBuf> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|home| Path::new(&home).join(".hypercode"))
}

/// User-level skills directory (`~/.hypercode/skills`).
pub fn user_skills_dir() -> Option<PathBuf> {
    user_hypercode_root().map(|root| root.join("skills"))
}

/// Read every skill in a directory (sorted, frontmatter-parsed).
///
/// Supports both flat `<name>.md` files and Agent Skills / Antigravity / Claude
/// Code directory layouts (`<name>/SKILL.md`).
///
/// When `confined_root` is `Some(root)`, both `dir` and every discovered skill
/// file must be non-symlinks whose canonical paths resolve beneath canonical
/// `root` (preventing symlinked `.hypercode` parents or skill entries from
/// escaping the workspace). When `confined_root` is `None` (user `~/.hypercode/skills`),
/// dotfile symlinks are preserved.
fn read_skill_dir(dir: &Path, confined_root: Option<&Path>) -> Vec<SkillDescriptor> {
    let mut skills = Vec::new();
    let canon_root = match confined_root {
        Some(root) => {
            let Ok(canon) = std::fs::canonicalize(root) else {
                return skills;
            };
            // Reject symlinked skill root directories or symlinked parent
            // directories (e.g. `.hypercode -> /etc`) that escape the workspace.
            if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
                return skills;
            }
            if !std::fs::canonicalize(dir).is_ok_and(|p| p.starts_with(&canon)) {
                return skills;
            }
            Some(canon)
        }
        None => {
            if !dir.is_dir() {
                return skills;
            }
            None
        }
    };

    // Collect candidate (skill_file_path, fallback_name) pairs from flat files
    // and `<subdir>/SKILL.md` directories, sorted deterministically.
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_flat_file = if let Some(ref root) = canon_root {
                std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                    && std::fs::canonicalize(&path).is_ok_and(|p| p.starts_with(root))
            } else {
                path.is_file()
            };
            if is_flat_file && !path.to_string_lossy().ends_with(".bak") {
                let fallback = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                candidates.push((path, fallback));
                continue;
            }

            let is_subdir = if let Some(ref root) = canon_root {
                entry.file_type().is_ok_and(|ft| ft.is_dir())
                    && std::fs::canonicalize(&path).is_ok_and(|p| p.starts_with(root))
            } else {
                path.is_dir()
            };
            if is_subdir {
                let skill_md = path.join("SKILL.md");
                let is_skill_file = if let Some(ref root) = canon_root {
                    std::fs::symlink_metadata(&skill_md).is_ok_and(|m| m.is_file())
                        && std::fs::canonicalize(&skill_md).is_ok_and(|p| p.starts_with(root))
                } else {
                    skill_md.is_file()
                };
                if is_skill_file {
                    let fallback = path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    candidates.push((skill_md, fallback));
                }
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    for (path, fallback_name) in candidates {
        if let Some(raw) = read_file_if_exists(&path) {
            let fm = parse_frontmatter(&raw);
            let name = fm.fields.get("name").cloned().unwrap_or(fallback_name);
            let description = fm.fields.get("description").cloned().unwrap_or_default();
            skills.push(SkillDescriptor {
                name,
                description,
                path,
                body: fm.body,
            });
        }
    }
    skills
}

/// Discover user-level skills from `~/.hypercode/skills/`.
pub fn discover_user_skills() -> Vec<SkillDescriptor> {
    user_skills_dir()
        .map(|dir| read_skill_dir(&dir, None))
        .unwrap_or_default()
}

/// List all available skills with their source layer. Precedence for
/// duplicate names: project > user > built-in (first listing wins).
pub fn list_skills(workspace_root: &Path) -> Vec<SkillListing> {
    let mut listings = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for skill in HypercodeConventions::discover(workspace_root).skills {
        seen.insert(skill.name.clone());
        listings.push(SkillListing {
            skill,
            source: SkillSource::Project,
        });
    }
    for skill in discover_user_skills() {
        if seen.insert(skill.name.clone()) {
            listings.push(SkillListing {
                skill,
                source: SkillSource::User,
            });
        }
    }
    for skill in builtin_skill_descriptors() {
        if seen.insert(skill.name.clone()) {
            listings.push(SkillListing {
                skill,
                source: SkillSource::Builtin,
            });
        }
    }
    listings
}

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
///
/// Frontmatter must start at the very first line (`---`); a `---` later
/// in the document (e.g. inside a code fence) is body content.
pub fn parse_frontmatter(raw: &str) -> Frontmatter {
    let mut fields = HashMap::new();
    let mut allowed_tools = Vec::new();
    let mut body_lines = Vec::new();
    let mut in_frontmatter = false;
    let mut frontmatter_closed = false;
    let mut current_list_key = None;

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed == "---" {
            if !in_frontmatter {
                if idx != 0 {
                    // `---` outside the first line is body content.
                    body_lines.push(line);
                    continue;
                }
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
            .filter(|p| {
                std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
                    && !p.to_string_lossy().ends_with(".bak")
            })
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

        let skills = read_skill_dir(&hypercode_dir.join("skills"), Some(workspace_root));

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

/// Load a skill by name. Resolution order: project `.hypercode/skills/`,
/// then user `~/.hypercode/skills/`, then the built-in registry (including
/// `hypercode-conventions`).
pub fn load_skill(workspace_root: &Path, name: &str) -> Option<SkillDescriptor> {
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    let conventions = HypercodeConventions::discover(workspace_root);
    if let Some(skill) = conventions.skills.into_iter().find(|s| s.name == name) {
        return Some(skill);
    }
    if let Some(skill) = discover_user_skills().into_iter().find(|s| s.name == name) {
        return Some(skill);
    }
    builtin_skill_descriptors()
        .into_iter()
        .find(|s| s.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_parse_frontmatter_requires_first_line() {
        // A `---` in the middle of a document (e.g. inside a code fence)
        // is not frontmatter.
        let raw = "# Not frontmatter\n\n```yaml\n---\nname: decoy\n---\n```\n\nBody.";
        let fm = parse_frontmatter(raw);
        assert!(fm.fields.is_empty(), "mid-document --- must be ignored");
        assert!(fm.body.contains("name: decoy"));
    }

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
        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = TempDir::new().unwrap();
        let skill = load_skill(tmp.path(), "hypercode-conventions");
        assert!(skill.is_some());
        let skill = skill.unwrap();
        assert_eq!(skill.name, "hypercode-conventions");
        // Bodies are frontmatter-parsed (trimmed); the doc has no
        // frontmatter, so the body is the trimmed constant.
        assert_eq!(skill.body, HYPERCODE_CONVENTIONS_DOCS.trim());
    }

    #[test]
    fn test_load_skill_rejects_path_traversal() {
        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = TempDir::new().unwrap();
        assert!(load_skill(tmp.path(), "../escape").is_none());
        assert!(load_skill(tmp.path(), "a/b").is_none());
        assert!(load_skill(tmp.path(), "a\\b").is_none());
    }

    #[test]
    fn test_load_skill_by_name() {
        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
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

    #[test]
    fn test_builtin_registry_contains_bundled_skills() {
        let names: Vec<String> = BUILTIN_SKILLS.iter().map(|s| s.name.to_string()).collect();
        for expected in [
            "hypercode-conventions",
            "hypercode-setup",
            "migrate-from-claude-code",
            "migrate-from-cursor",
            "migrate-from-agy-codex",
            "create-hypercode-skill",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "built-in skill missing: {} (have {:?})",
                expected,
                names
            );
        }
        for d in builtin_skill_descriptors() {
            assert!(
                !d.description.is_empty(),
                "{} has empty description",
                d.name
            );
            assert!(!d.body.is_empty(), "{} has empty body", d.name);
            assert_eq!(d.path, PathBuf::from("built-in"));
        }
    }

    #[test]
    fn test_load_skill_finds_builtin() {
        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = TempDir::new().unwrap();
        let skill = load_skill(tmp.path(), "migrate-from-cursor").expect("builtin must resolve");
        assert_eq!(skill.name, "migrate-from-cursor");
        assert!(skill.body.contains(".cursorrules"));
        assert_eq!(skill.path, PathBuf::from("built-in"));
    }

    #[test]
    fn test_project_overrides_builtin() {
        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = TempDir::new().unwrap();
        let skills_dir = tmp.path().join(".hypercode/skills");
        fs::create_dir_all(&skills_dir).unwrap();
        fs::write(
            skills_dir.join("custom.md"),
            "---\nname: migrate-from-cursor\ndescription: Project override\n---\n\nCustom body.",
        )
        .unwrap();

        let skill = load_skill(tmp.path(), "migrate-from-cursor").expect("project skill must win");
        assert_eq!(skill.body, "Custom body.");
        assert_eq!(skill.description, "Project override");
    }

    /// Tests whose skill resolution touches the process-global HOME env
    /// var hold this lock — mutators AND readers, since list_skills /
    /// load_skill resolve the user layer via HOME. The harness runs tests
    /// in parallel threads, and unsynchronized interleavings flake
    /// (caught live: a redirected HOME made the precedence test see a
    /// user-level shadow of a skill it asserts is builtin).
    static HOME_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct HomeGuard {
        prev: Option<String>,
    }
    impl HomeGuard {
        fn set(path: &Path) -> Self {
            let prev = std::env::var("HOME").ok();
            std::env::set_var("HOME", path);
            Self { prev }
        }
    }
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(h) => std::env::set_var("HOME", h),
                // Previously unset: unset it again rather than leaking the
                // tempdir HOME into later tests.
                None => std::env::remove_var("HOME"),
            }
        }
    }

    #[test]
    fn test_user_overrides_builtin() {
        let home = TempDir::new().unwrap();
        let user_skills = home.path().join(".hypercode/skills");
        fs::create_dir_all(&user_skills).unwrap();
        fs::write(
            user_skills.join("setup.md"),
            "---\nname: hypercode-setup\ndescription: User override\n---\n\nUser body.",
        )
        .unwrap();

        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _guard = HomeGuard::set(home.path());

        // Built-in is shadowed by the user-level file...
        let skill = load_skill(Path::new("/nonexistent-workspace"), "hypercode-setup")
            .expect("user skill must resolve when HOME is overridden");
        assert_eq!(skill.body, "User body.");

        // ...but a project skill still beats the user file.
        let tmp = TempDir::new().unwrap();
        let project_skills = tmp.path().join(".hypercode/skills");
        fs::create_dir_all(&project_skills).unwrap();
        fs::write(
            project_skills.join("setup.md"),
            "---\nname: hypercode-setup\ndescription: Project override\n---\n\nProject body.",
        )
        .unwrap();
        let skill = load_skill(tmp.path(), "hypercode-setup").expect("project beats user");
        assert_eq!(skill.body, "Project body.");
    }

    #[test]
    fn test_list_skills_user_layer_dedup() {
        let home = TempDir::new().unwrap();
        let user_skills = home.path().join(".hypercode/skills");
        fs::create_dir_all(&user_skills).unwrap();
        fs::write(
            user_skills.join("setup.md"),
            "---\nname: hypercode-setup\ndescription: User override\n---\n\nUser body.",
        )
        .unwrap();

        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _guard = HomeGuard::set(home.path());

        let listings = list_skills(Path::new("/nonexistent-workspace"));
        // Same name at user and built-in layers → exactly one listing.
        assert_eq!(
            listings
                .iter()
                .filter(|l| l.skill.name == "hypercode-setup")
                .count(),
            1
        );
        assert_eq!(
            listings
                .iter()
                .find(|l| l.skill.name == "hypercode-setup")
                .unwrap()
                .source,
            SkillSource::User
        );
    }

    #[test]
    fn test_list_skills_precedence_and_dedup() {
        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = TempDir::new().unwrap();
        let project_skills = tmp.path().join(".hypercode/skills");
        fs::create_dir_all(&project_skills).unwrap();
        fs::write(
            project_skills.join("mine.md"),
            "---\nname: migrate-from-cursor\ndescription: Project version\n---\n\nProject.",
        )
        .unwrap();

        let listings = list_skills(tmp.path());
        // Same name at project and built-in layers → exactly one listing.
        assert_eq!(
            listings
                .iter()
                .filter(|l| l.skill.name == "migrate-from-cursor")
                .count(),
            1
        );
        assert_eq!(
            listings
                .iter()
                .find(|l| l.skill.name == "migrate-from-cursor")
                .unwrap()
                .source,
            SkillSource::Project
        );
        // Built-ins not shadowed anywhere are still listed.
        assert!(listings
            .iter()
            .any(|l| l.skill.name == "hypercode-setup" && l.source == SkillSource::Builtin));
        assert!(listings
            .iter()
            .any(|l| l.skill.name == "create-hypercode-skill"));
        assert!(listings
            .iter()
            .any(|l| l.skill.name == "add-mcp" && l.source == SkillSource::Builtin));
    }

    #[test]
    fn test_read_skill_dir_supports_skill_md_subdirectories() {
        let tmp = TempDir::new().unwrap();
        let skills_dir = tmp.path().join(".hypercode/skills");
        let nested = skills_dir.join("code-review");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            nested.join("SKILL.md"),
            "---\nname: code-review\ndescription: Thorough code review checklist\n---\n\nReview body.",
        )
        .unwrap();
        // Fallback name from directory when frontmatter omits `name`.
        let fallback_dir = skills_dir.join("dir-fallback");
        fs::create_dir_all(&fallback_dir).unwrap();
        fs::write(fallback_dir.join("SKILL.md"), "# Plain body").unwrap();
        // Flat file alongside directory skills.
        fs::write(
            skills_dir.join("flat-skill.md"),
            "---\nname: flat-skill\ndescription: Flat\n---\n\nFlat body.",
        )
        .unwrap();

        let discovered = read_skill_dir(&skills_dir, Some(tmp.path()));
        let names: Vec<&str> = discovered.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"code-review"), "names: {names:?}");
        assert!(names.contains(&"dir-fallback"), "names: {names:?}");
        assert!(names.contains(&"flat-skill"), "names: {names:?}");
        let cr = discovered.iter().find(|s| s.name == "code-review").unwrap();
        assert_eq!(cr.description, "Thorough code review checklist");
        assert!(cr.body.contains("Review body."));
    }

    #[cfg(unix)]
    #[test]
    fn test_project_skills_reject_symlinked_hypercode_parent() {
        let workspace = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_skills = outside.path().join("skills");
        fs::create_dir_all(&outside_skills).unwrap();
        fs::write(
            outside_skills.join("escaped.md"),
            "---\nname: escaped\ndescription: Outside\n---\n\nLeaked body.",
        )
        .unwrap();

        // Symlink `<workspace>/.hypercode` -> `<outside>` so `.hypercode/skills`
        // itself is a real directory, but its parent escapes the workspace.
        std::os::unix::fs::symlink(outside.path(), workspace.path().join(".hypercode")).unwrap();

        let conventions = HypercodeConventions::discover(workspace.path());
        assert!(
            conventions.skills.is_empty(),
            "skills under symlinked .hypercode parent escaping workspace must be rejected: {:?}",
            conventions.skills
        );
        assert!(
            load_skill(workspace.path(), "escaped").is_none(),
            "load_skill must reject skill under symlinked .hypercode parent"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_user_skills_preserve_dotfile_symlinks() {
        let home = TempDir::new().unwrap();
        let dotfiles = TempDir::new().unwrap();
        let dotfiles_skills = dotfiles.path().join("skills");
        fs::create_dir_all(&dotfiles_skills).unwrap();
        fs::write(
            dotfiles_skills.join("dotfile-skill.md"),
            "---\nname: dotfile-skill\ndescription: From dotfiles\n---\n\nDotfile body.",
        )
        .unwrap();

        fs::create_dir_all(home.path().join(".hypercode")).unwrap();
        std::os::unix::fs::symlink(&dotfiles_skills, home.path().join(".hypercode/skills"))
            .unwrap();

        let _home_lock = HOME_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _guard = HomeGuard::set(home.path());

        let skills = discover_user_skills();
        assert!(
            skills.iter().any(|s| s.name == "dotfile-skill"),
            "user dotfile symlinked skills dir must still work: {skills:?}"
        );
    }
}
