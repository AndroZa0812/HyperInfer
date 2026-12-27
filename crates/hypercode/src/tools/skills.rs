//! Skill management tools: `use_skill`, `list_skills`, and `save_skill`.

use crate::conventions::SkillSource;
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use serde::Deserialize;
use std::io::Write;
use std::path::Path;

pub(crate) fn source_label(source: SkillSource) -> &'static str {
    match source {
        SkillSource::Project => "project",
        SkillSource::User => "user",
        SkillSource::Builtin => "built-in",
    }
}

fn ensure_inside_root(path: &Path, root: &Path) -> Result<(), String> {
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|e| format!("Cannot resolve root {}: {}", root.display(), e))?;
    let existing = path
        .ancestors()
        .find(|a| a.exists())
        .ok_or_else(|| format!("Cannot resolve ancestor for {}", path.display()))?;
    let canonical_existing = std::fs::canonicalize(existing)
        .map_err(|e| format!("Cannot resolve {}: {}", existing.display(), e))?;
    if canonical_existing.starts_with(&canonical_root) {
        Ok(())
    } else {
        Err(format!(
            "{} resolves outside {}",
            path.display(),
            root.display()
        ))
    }
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Ensure every component of `.hypercode/pending/skills` under `workspace_root`
/// is a real (non-symlink) directory and that the canonical staging path equals
/// `<canonical_workspace>/.hypercode/pending/skills` (preventing both workspace
/// escapes and in-workspace staging bypasses such as symlinking to `.hypercode/skills`).
fn ensure_real_staging_dir(workspace_root: &Path) -> Result<std::path::PathBuf, String> {
    let canonical_root = std::fs::canonicalize(workspace_root).map_err(|e| {
        format!(
            "Cannot resolve workspace root {}: {}",
            workspace_root.display(),
            e
        )
    })?;
    let mut cur = canonical_root.clone();
    for segment in [".hypercode", "pending", "skills"] {
        cur.push(segment);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Refusing symlinked staging directory component: {}",
                        cur.display()
                    ));
                }
                if !meta.file_type().is_dir() {
                    return Err(format!(
                        "Staging path component is not a directory: {}",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(err) = std::fs::create_dir(&cur) {
                    if err.kind() != std::io::ErrorKind::AlreadyExists
                        || !std::fs::symlink_metadata(&cur).is_ok_and(|m| m.is_dir())
                    {
                        return Err(format!(
                            "Failed to create staging directory {}: {}",
                            cur.display(),
                            err
                        ));
                    }
                }
            }
            Err(e) => {
                return Err(format!("Failed to inspect {}: {}", cur.display(), e));
            }
        }
    }
    let canonical_dir = std::fs::canonicalize(&cur)
        .map_err(|e| format!("Cannot resolve staging dir {}: {}", cur.display(), e))?;
    let expected = canonical_root.join(".hypercode/pending/skills");
    if canonical_dir != expected {
        return Err(format!(
            "Staging directory {} resolved to {} instead of {}",
            cur.display(),
            canonical_dir.display(),
            expected.display()
        ));
    }
    Ok(canonical_dir)
}

/// Atomically publish a brand-new skill file without exposing partial writes or
/// overwriting an existing file/symlink: writes to a unique temp file in the
/// destination directory, flushes it, links it into `target` (`hard_link` fails
/// atomically with `AlreadyExists` without overwriting), and removes the temp file.
fn write_new_file(target: &Path, content: &str) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("Target path has no parent directory: {}", target.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".skill-tmp-{}-{}.tmp", std::process::id(), nanos));

    let write_res = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .and_then(|mut file| {
            file.write_all(content.as_bytes())?;
            file.flush()
        });
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed to write temporary skill file: {}", e));
    }

    let publish_res = std::fs::hard_link(&tmp_path, target);
    let _ = std::fs::remove_file(&tmp_path);
    publish_res.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "Skill file already exists at {} (refusing to overwrite)",
                target.display()
            )
        } else {
            format!("Failed to publish {}: {}", target.display(), e)
        }
    })
}

#[derive(Deserialize)]
struct UseSkillArgs {
    name: String,
}

/// Tool that loads a skill by name and returns its body.
pub struct UseSkillTool;

#[async_trait]
impl Tool for UseSkillTool {
    fn name(&self) -> &str {
        "use_skill"
    }

    fn requires_approval(&self) -> bool {
        false
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "use_skill".to_string(),
            description: "Load a skill by name and return its instructions. Use this when a task matches a skill listed in the available skills.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Skill name (a leading '$' or '/' is ignored)."
                    }
                },
                "required": ["name"]
            }),
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolOutput {
        let parsed: UseSkillArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(format!("Invalid arguments for use_skill: {}", e)),
        };
        let name = parsed.name.trim().trim_start_matches(['$', '/']).trim();
        if name.is_empty() || name.contains("..") || name.contains('/') || name.contains('\\') {
            return ToolOutput::error(format!("Invalid skill name: {:?}", parsed.name));
        }
        match crate::conventions::load_skill(&ctx.workspace_root, name) {
            Some(skill) => {
                // Enforce source-specific containment before returning skill body:
                // built-in skills use the sentinel path "built-in"; on-disk skills
                // must not be symlinks and must resolve inside their allowed root.
                let is_virtual_builtin = skill.path == Path::new("built-in")
                    && crate::conventions::builtin_skill_descriptors()
                        .iter()
                        .any(|b| b.name == skill.name);
                if !is_virtual_builtin {
                    if is_symlink(&skill.path) {
                        return ToolOutput::error(format!(
                            "Refusing to load symlinked skill file: {}",
                            skill.path.display()
                        ));
                    }
                    let is_project_path = skill.path.starts_with(&ctx.workspace_root);
                    let confined = if is_project_path {
                        ensure_inside_root(&skill.path, &ctx.workspace_root).is_ok()
                    } else {
                        crate::conventions::user_skills_dir()
                            .is_some_and(|u| ensure_inside_root(&skill.path, &u).is_ok())
                    };
                    if !confined {
                        return ToolOutput::error(format!(
                            "Refusing to load skill outside allowed directory: {}",
                            skill.path.display()
                        ));
                    }
                }
                let mut out = format!(
                    "# Skill: {} ({})\n\n{}",
                    skill.name,
                    skill.path.display(),
                    skill.body
                );
                if skill.path.file_name().is_some_and(|n| n == "SKILL.md") {
                    if let Some(parent) = skill.path.parent() {
                        let in_workspace = ensure_inside_root(parent, &ctx.workspace_root).is_ok();
                        let in_user_skills = crate::conventions::user_skills_dir()
                            .is_some_and(|u| ensure_inside_root(parent, &u).is_ok());
                        if in_workspace || in_user_skills {
                            if let Ok(entries) = std::fs::read_dir(parent) {
                                let mut companions: Vec<String> = entries
                                    .flatten()
                                    .map(|e| e.path())
                                    .filter(|p| !is_symlink(p))
                                    .filter_map(|p| {
                                        p.file_name().map(|n| n.to_string_lossy().to_string())
                                    })
                                    .filter(|n| n != "SKILL.md")
                                    .collect();
                                companions.sort();
                                if !companions.is_empty() {
                                    out.push_str("\n\nCompanion files:\n");
                                    for companion in companions {
                                        out.push_str(&format!("- {}\n", companion));
                                    }
                                }
                            }
                        }
                    }
                }
                ToolOutput::success(out)
            }
            None => {
                let available = crate::conventions::list_skills(&ctx.workspace_root);
                if available.is_empty() {
                    ToolOutput::error(format!(
                        "Skill '{}' not found. No skills are available.",
                        name
                    ))
                } else {
                    let listing = available
                        .iter()
                        .map(|l| format!("{} ({})", l.skill.name, source_label(l.source)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    ToolOutput::error(format!(
                        "Skill '{}' not found. Available skills: {}",
                        name, listing
                    ))
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct ListSkillsArgs {
    query: Option<String>,
}

/// Tool that lists available skills, optionally filtered by a query.
pub struct ListSkillsTool;

#[async_trait]
impl Tool for ListSkillsTool {
    fn name(&self) -> &str {
        "list_skills"
    }

    fn requires_approval(&self) -> bool {
        false
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_skills".to_string(),
            description: "List available skills (live, discovered fresh). Optionally filter by a case-insensitive substring matched against name or description.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional case-insensitive substring to match against skill name or description."
                    }
                },
                "required": []
            }),
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolOutput {
        let parsed: ListSkillsArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => {
                return ToolOutput::error(format!("Invalid arguments for list_skills: {}", e))
            }
        };
        let query = parsed
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty());
        let needle = query.map(str::to_lowercase);
        let mut out = String::new();
        for listing in crate::conventions::list_skills(&ctx.workspace_root) {
            if let Some(needle) = &needle {
                if !listing.skill.name.to_lowercase().contains(needle)
                    && !listing.skill.description.to_lowercase().contains(needle)
                {
                    continue;
                }
            }
            out.push_str(&format!(
                "- {} [{}]: {}\n",
                listing.skill.name,
                source_label(listing.source),
                listing.skill.description
            ));
        }
        if out.is_empty() {
            out = match &query {
                Some(q) => format!("No skills matching '{}'.", q),
                None => "No skills available.".to_string(),
            };
        }
        if let Ok(staged) = crate::skills_staging::list_staged_skills(&ctx.workspace_root) {
            if !staged.is_empty() {
                out.push_str("\nPending staged skills:\n");
                for name in &staged {
                    out.push_str(&format!("- {}\n", name));
                }
            }
        }
        ToolOutput::success(out.trim_end().to_string())
    }
}

#[derive(Deserialize)]
struct SaveSkillArgs {
    name: String,
    description: String,
    body: String,
    #[serde(default)]
    scope: Option<String>,
}

/// Tool that saves a new skill (project: staged for approval; user: direct).
pub struct SaveSkillTool;

#[async_trait]
impl Tool for SaveSkillTool {
    fn name(&self) -> &str {
        "save_skill"
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "save_skill".to_string(),
            description: "Save a new skill. Project scope stages it under .hypercode/pending/skills/ for approval; user scope writes directly to ~/.hypercode/skills/.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Skill name: 1-64 chars, ASCII alphanumeric, '-' or '_'." },
                    "description": { "type": "string", "description": "Single-line, non-empty description." },
                    "body": { "type": "string", "description": "Non-empty skill body (markdown)." },
                    "scope": { "type": "string", "enum": ["project", "user"], "description": "Where to save. Defaults to 'project'." }
                },
                "required": ["name", "description", "body"]
            }),
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolOutput {
        let parsed: SaveSkillArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolOutput::error(format!("Invalid arguments for save_skill: {}", e)),
        };
        let name = parsed.name.trim();
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return ToolOutput::error(format!(
                "Invalid skill name {:?}: must be 1-64 ASCII alphanumeric, '-' or '_'",
                parsed.name
            ));
        }
        if parsed.description.contains('\n') || parsed.description.contains('\r') {
            return ToolOutput::error(
                "Skill description must be a single line (no newlines).".to_string(),
            );
        }
        let description = parsed.description.trim();
        if description.is_empty() {
            return ToolOutput::error("Skill description must not be empty.".to_string());
        }
        if parsed.body.trim().is_empty() {
            return ToolOutput::error("Skill body must not be empty.".to_string());
        }
        let scope = parsed.scope.as_deref().unwrap_or("project");
        let content = format!(
            "---\nname: {}\ndescription: {}\n---\n\n{}\n",
            name,
            description,
            parsed.body.trim_end()
        );
        match scope {
            "project" => {
                let dir = match ensure_real_staging_dir(&ctx.workspace_root) {
                    Ok(d) => d,
                    Err(e) => return ToolOutput::error(e),
                };
                let target = dir.join(format!("{}.md", name));
                if let Err(e) = write_new_file(&target, &content) {
                    return ToolOutput::error(e);
                }
                ToolOutput::success(format!(
                    "Skill '{}' staged at {}. Run '/skills approve {}' to activate it, or '/skills diff {}' to review it first.",
                    name,
                    target.display(),
                    name,
                    name
                ))
            }
            "user" => {
                let Some(dir) = crate::conventions::user_skills_dir() else {
                    return ToolOutput::error(
                        "Could not determine user skills directory (HOME/USERPROFILE unset)."
                            .to_string(),
                    );
                };
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    return ToolOutput::error(format!(
                        "Failed to create user skills directory: {}",
                        e
                    ));
                }
                let target = dir.join(format!("{}.md", name));
                if let Err(e) = write_new_file(&target, &content) {
                    return ToolOutput::error(e);
                }
                ToolOutput::success(format!("Skill '{}' saved to {}.", name, target.display()))
            }
            other => ToolOutput::error(format!(
                "Invalid scope {:?}: expected 'project' or 'user'",
                other
            )),
        }
    }
}

#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;
