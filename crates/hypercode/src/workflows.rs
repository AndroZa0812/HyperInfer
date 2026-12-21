//! `.hypercode/workflows/*.toml` parameterized workflow templates.

use crate::recipe::RecipeError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkflowError {
    #[error("workflow not found: {0}")]
    NotFound(String),
    #[error("missing required param '{param}' for workflow '{workflow}'")]
    MissingRequiredParam { workflow: String, param: String },
    #[error("failed to parse workflow: {0}")]
    ParseError(String),
    #[error("I/O error: {0}")]
    Io(String),
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowParam {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub default: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowTemplate {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub params: Vec<WorkflowParam>,
    pub prompt: String,
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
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

/// Discover all workflow templates in `.hypercode/workflows/*.toml`.
pub fn discover_workflows(workspace_root: &Path) -> Vec<WorkflowTemplate> {
    let workflows_dir = workspace_root.join(".hypercode/workflows");
    let mut templates = Vec::new();

    if !workflows_dir.is_dir() {
        return templates;
    }

    let mut files = list_dir_files(&workflows_dir);
    files.sort();

    for path in files {
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        if let Some(raw) = read_file_if_exists(&path) {
            match toml::from_str::<WorkflowTemplate>(&raw) {
                Ok(mut template) => {
                    template.source_path = Some(path);
                    templates.push(template);
                }
                Err(e) => {
                    eprintln!(
                        "Warning: failed to parse workflow {}: {}",
                        path.display(),
                        e
                    );
                }
            }
        }
    }

    templates.sort_by(|a, b| a.name.cmp(&b.name));
    templates
}

/// Find a workflow template by name.
pub fn find_workflow(workspace_root: &Path, name: &str) -> Option<WorkflowTemplate> {
    discover_workflows(workspace_root)
        .into_iter()
        .find(|t| t.name == name)
}

impl From<RecipeError> for WorkflowError {
    fn from(err: RecipeError) -> Self {
        match err {
            RecipeError::MissingRequiredParam { recipe, param } => {
                WorkflowError::MissingRequiredParam {
                    workflow: recipe,
                    param,
                }
            }
            other => WorkflowError::ParseError(other.to_string()),
        }
    }
}

impl From<WorkflowParam> for crate::recipe::RecipeParameter {
    fn from(param: WorkflowParam) -> Self {
        Self {
            name: param.name,
            description: param.description,
            param_type: crate::recipe::ParameterType::String,
            required: param.required,
            default: param.default,
            values: Vec::new(),
        }
    }
}

impl From<WorkflowTemplate> for crate::recipe::Recipe {
    fn from(template: WorkflowTemplate) -> Self {
        Self {
            title: template.name,
            description: template.description,
            model: None,
            approval_mode: None,
            instructions: template.prompt,
            parameters: template.params.into_iter().map(Into::into).collect(),
            mcp_servers: Vec::new(),
            sub_recipes: Vec::new(),
            source_path: template.source_path,
        }
    }
}

impl From<&WorkflowTemplate> for crate::recipe::Recipe {
    fn from(template: &WorkflowTemplate) -> Self {
        template.clone().into()
    }
}

/// Render a workflow template with the given parameter values.
///
/// Workflows are a thin TOML front-end over the recipe engine: they render in
/// legacy mode, which preserves unresolved `{{param}}` tokens.
pub fn render_workflow(
    template: &WorkflowTemplate,
    values: &HashMap<String, String>,
) -> Result<String, WorkflowError> {
    let recipe = crate::recipe::Recipe::from(template);
    let resolved =
        crate::recipe::resolve_parameters(&recipe, values, crate::recipe::RenderPolicy::Legacy)?;
    Ok(crate::recipe::render_template(
        &recipe.instructions,
        &resolved,
        crate::recipe::RenderPolicy::Legacy,
        &recipe.title,
    )?)
}

/// Parse `key=value` argument tokens into a HashMap.
///
/// Delegates to [`crate::recipe::parse_key_value_args`], which owns the
/// canonical implementation.
pub fn parse_key_value_args(args: &[&str]) -> HashMap<String, String> {
    crate::recipe::parse_key_value_args(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_discover_workflows_empty() {
        let tmp = TempDir::new().unwrap();
        let workflows = discover_workflows(tmp.path());
        assert!(workflows.is_empty());
    }

    #[test]
    fn test_discover_workflows() {
        let tmp = TempDir::new().unwrap();
        let workflows_dir = tmp.path().join(".hypercode/workflows");
        fs::create_dir_all(&workflows_dir).unwrap();

        let workflow_toml = r#"name = "code-review"
description = "Review a PR"
prompt = "Review PR {{pr_number}} focusing on {{focus}}."
[[params]]
name = "pr_number"
required = true
[[params]]
name = "focus"
required = false
default = "all"
"#;
        fs::write(workflows_dir.join("code-review.toml"), workflow_toml).unwrap();

        let workflows = discover_workflows(tmp.path());
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].name, "code-review");
        assert_eq!(workflows[0].params.len(), 2);
    }

    #[test]
    fn test_find_workflow() {
        let tmp = TempDir::new().unwrap();
        let workflows_dir = tmp.path().join(".hypercode/workflows");
        fs::create_dir_all(&workflows_dir).unwrap();

        let workflow_toml = r#"name = "test-workflow"
params = []
prompt = "Hello {{name}}!"
"#;
        fs::write(workflows_dir.join("test.toml"), workflow_toml).unwrap();

        let wf = find_workflow(tmp.path(), "test-workflow");
        assert!(wf.is_some());
        assert_eq!(wf.unwrap().name, "test-workflow");

        let missing = find_workflow(tmp.path(), "nonexistent");
        assert!(missing.is_none());
    }

    #[test]
    fn test_render_workflow() {
        let template = WorkflowTemplate {
            name: "greet".to_string(),
            description: String::new(),
            params: vec![WorkflowParam {
                name: "name".to_string(),
                description: String::new(),
                required: true,
                default: None,
            }],
            prompt: "Hello {{name}}!".to_string(),
            source_path: None,
        };

        let mut values = HashMap::new();
        values.insert("name".to_string(), "World".to_string());

        let result = render_workflow(&template, &values).unwrap();
        assert_eq!(result, "Hello World!");
    }

    #[test]
    fn test_render_workflow_default_value() {
        let template = WorkflowTemplate {
            name: "greet".to_string(),
            description: String::new(),
            params: vec![WorkflowParam {
                name: "name".to_string(),
                description: String::new(),
                required: false,
                default: Some("World".to_string()),
            }],
            prompt: "Hello {{name}}!".to_string(),
            source_path: None,
        };

        let values = HashMap::new();
        let result = render_workflow(&template, &values).unwrap();
        assert_eq!(result, "Hello World!");
    }

    #[test]
    fn test_render_workflow_missing_required() {
        let template = WorkflowTemplate {
            name: "greet".to_string(),
            description: String::new(),
            params: vec![WorkflowParam {
                name: "name".to_string(),
                description: String::new(),
                required: true,
                default: None,
            }],
            prompt: "Hello {{name}}!".to_string(),
            source_path: None,
        };

        let values = HashMap::new();
        let result = render_workflow(&template, &values);
        assert!(matches!(
            result,
            Err(WorkflowError::MissingRequiredParam { .. })
        ));
    }

    #[test]
    fn test_parse_key_value_args() {
        let args = vec!["name=World", "focus=\"security\"", "count=42"];
        let map = parse_key_value_args(&args);
        assert_eq!(map.get("name"), Some(&"World".to_string()));
        assert_eq!(map.get("focus"), Some(&"security".to_string()));
        assert_eq!(map.get("count"), Some(&"42".to_string()));
    }

    #[test]
    fn test_parse_key_value_args_single_quotes() {
        let args = vec!["msg='hello world'"];
        let map = parse_key_value_args(&args);
        assert_eq!(map.get("msg"), Some(&"hello world".to_string()));
    }

    #[test]
    fn test_workflow_converts_to_recipe() {
        let wf = WorkflowTemplate {
            name: "review".into(),
            description: "d".into(),
            params: vec![WorkflowParam {
                name: "pr".into(),
                description: String::new(),
                required: true,
                default: None,
            }],
            prompt: "Review {{pr}}".into(),
            source_path: None,
        };
        let recipe = crate::recipe::Recipe::from(wf);
        assert_eq!(recipe.title, "review");
        assert_eq!(recipe.instructions, "Review {{pr}}");
        assert_eq!(recipe.parameters[0].name, "pr");
        assert_eq!(
            recipe.parameters[0].param_type,
            crate::recipe::ParameterType::String
        );
    }

    #[test]
    fn test_render_workflow_preserves_literal_optional_param() {
        let wf = WorkflowTemplate {
            name: "greet".into(),
            description: String::new(),
            params: vec![WorkflowParam {
                name: "name".into(),
                description: String::new(),
                required: false,
                default: None,
            }],
            prompt: "Hello {{name}}".into(),
            source_path: None,
        };
        assert_eq!(
            render_workflow(&wf, &HashMap::new()).unwrap(),
            "Hello {{name}}"
        );
    }

    #[test]
    fn test_render_workflow_missing_required_still_matches_error() {
        let wf = WorkflowTemplate {
            name: "greet".into(),
            description: String::new(),
            params: vec![WorkflowParam {
                name: "name".into(),
                description: String::new(),
                required: true,
                default: None,
            }],
            prompt: "Hello {{name}}".into(),
            source_path: None,
        };
        assert!(matches!(
            render_workflow(&wf, &HashMap::new()),
            Err(WorkflowError::MissingRequiredParam { .. })
        ));
    }
}
