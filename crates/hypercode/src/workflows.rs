//! `.hypercode/workflows/*.toml` parameterized workflow templates.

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

/// Render a workflow template with the given parameter values.
pub fn render_workflow(
    template: &WorkflowTemplate,
    values: &HashMap<String, String>,
) -> Result<String, WorkflowError> {
    let mut resolved = values.clone();

    for param in &template.params {
        if !resolved.contains_key(&param.name) {
            if let Some(default) = &param.default {
                resolved.insert(param.name.clone(), default.clone());
            } else if param.required {
                return Err(WorkflowError::MissingRequiredParam {
                    workflow: template.name.clone(),
                    param: param.name.clone(),
                });
            }
        }
    }

    let mut result = template.prompt.clone();
    for (key, value) in &resolved {
        let placeholder = format!("{{{{{}}}}}", key);
        result = result.replace(&placeholder, value);
    }

    Ok(result)
}

/// Parse `key=value` argument tokens into a HashMap.
pub fn parse_key_value_args(args: &[&str]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for arg in args {
        if let Some(eq_pos) = arg.find('=') {
            let key = &arg[..eq_pos];
            let value = &arg[eq_pos + 1..];
            let value = value.trim();
            let value = if value.len() >= 2
                && ((value.starts_with('"') && value.ends_with('"'))
                    || (value.starts_with('\'') && value.ends_with('\'')))
            {
                value[1..value.len() - 1].to_string()
            } else {
                value.to_string()
            };
            map.insert(key.to_string(), value);
        }
    }
    map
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
}
