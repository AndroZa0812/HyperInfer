//! Portable YAML recipes: `.hypercode/recipes/*.{yaml,yml}`.
//!
//! A recipe packages instructions, typed parameters, optional model/approval
//! overrides, recipe-scoped MCP servers, and composable sub-recipes.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Maximum size of a recipe file in bytes (1 MiB).
pub const MAX_RECIPE_FILE_BYTES: u64 = 1_048_576;

/// Errors produced while loading, validating, or expanding a recipe.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RecipeError {
    #[error("recipe not found: {0}")]
    NotFound(String),
    #[error("failed to parse recipe '{path}': {message}")]
    Parse { path: String, message: String },
    #[error("invalid recipe '{recipe}': {message}")]
    Invalid { recipe: String, message: String },
    #[error("I/O error reading recipe '{path}': {message}")]
    Io { path: String, message: String },
    #[error("missing required parameter '{param}' for recipe '{recipe}'")]
    MissingRequiredParam { recipe: String, param: String },
    #[error("unknown parameter '{param}' for recipe '{recipe}'")]
    UnknownParam { recipe: String, param: String },
    #[error("invalid value '{value}' for parameter '{param}' of recipe '{recipe}': {reason}")]
    InvalidParamValue {
        recipe: String,
        param: String,
        value: String,
        reason: String,
    },
    #[error("unknown MCP server '{server}' referenced by recipe '{recipe}'")]
    UnknownMcpServer { recipe: String, server: String },
    #[error("MCP server '{server}' referenced by recipe '{recipe}' is disabled")]
    DisabledMcpServer { recipe: String, server: String },
    #[error("recipe cycle detected: {chain}")]
    CycleDetected { chain: String },
    #[error("recipe nesting exceeds max depth {max}: {chain}")]
    MaxDepthExceeded { max: usize, chain: String },
    #[error("recipe path escapes the allowed root: {path}")]
    PathEscape { path: String },
}

/// Type of a recipe parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterType {
    #[default]
    String,
    Number,
    Boolean,
    Enum,
}

/// A typed recipe parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeParameter {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "type")]
    pub param_type: ParameterType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, deserialize_with = "de_opt_scalar_string")]
    pub default: Option<String>,
    #[serde(default, deserialize_with = "de_vec_scalar_string")]
    pub values: Vec<String>,
}

/// An MCP server used by a recipe: either a reference to an existing
/// `.hypercode/mcp.json` entry or an inline, recipe-scoped definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RecipeMcpServer {
    Reference(String),
    Inline(crate::mcp::config::McpServerConfig),
}

/// A nested recipe invoked by this recipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubRecipe {
    pub recipe: String,
    #[serde(default, deserialize_with = "de_map_scalar_string")]
    pub parameters: HashMap<String, String>,
}

/// A parsed YAML recipe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub approval_mode: Option<String>,
    #[serde(alias = "prompt")]
    pub instructions: String,
    #[serde(default, alias = "params")]
    pub parameters: Vec<RecipeParameter>,
    #[serde(default)]
    pub mcp_servers: Vec<RecipeMcpServer>,
    #[serde(default)]
    pub sub_recipes: Vec<SubRecipe>,
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
}

fn yaml_scalar_to_string(value: &serde_yaml_ng::Value) -> Option<String> {
    match value {
        serde_yaml_ng::Value::String(s) => Some(s.clone()),
        serde_yaml_ng::Value::Number(n) => Some(n.to_string()),
        serde_yaml_ng::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn de_opt_scalar_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_yaml_ng::Value>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(value) => yaml_scalar_to_string(&value)
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom("expected a string, number, or boolean")),
    }
}

fn de_vec_scalar_string<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values = Vec::<serde_yaml_ng::Value>::deserialize(deserializer)?;
    values
        .iter()
        .map(|value| {
            yaml_scalar_to_string(value)
                .ok_or_else(|| serde::de::Error::custom("expected a string, number, or boolean"))
        })
        .collect()
}

fn de_map_scalar_string<'de, D>(deserializer: D) -> Result<HashMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values = HashMap::<String, serde_yaml_ng::Value>::deserialize(deserializer)?;
    values
        .into_iter()
        .map(|(key, value)| {
            yaml_scalar_to_string(&value)
                .map(|value| (key, value))
                .ok_or_else(|| serde::de::Error::custom("expected a string, number, or boolean"))
        })
        .collect()
}

/// Parse a YAML recipe string. `path` is recorded on the recipe and used in
/// error messages.
pub fn parse_recipe_yaml(raw: &str, path: &Path) -> Result<Recipe, RecipeError> {
    let mut recipe: Recipe = serde_yaml_ng::from_str(raw).map_err(|e| RecipeError::Parse {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    recipe.source_path = Some(path.to_path_buf());
    validate_recipe(&recipe)?;
    Ok(recipe)
}

/// Rendering policy controlling how `{{placeholder}}` tokens are resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderPolicy {
    /// Strict: unknown placeholders and undeclared supplied parameters are
    /// errors; unresolved optional parameters resolve to the empty string.
    #[default]
    Strict,
    /// Legacy (TOML workflows): unknown placeholders stay literal and
    /// undeclared supplied parameters are kept.
    Legacy,
}

/// Validate a parsed recipe.
pub fn validate_recipe(recipe: &Recipe) -> Result<(), RecipeError> {
    let name = recipe.title.clone();
    let invalid = |message: String| RecipeError::Invalid {
        recipe: name.clone(),
        message,
    };

    if recipe.title.trim().is_empty() {
        return Err(invalid("title must not be empty".into()));
    }
    if recipe.instructions.trim().is_empty() {
        return Err(invalid("instructions must not be empty".into()));
    }
    if let Some(mode) = &recipe.approval_mode {
        if crate::agent::ApprovalMode::parse_str(mode).is_none() {
            return Err(invalid(format!("unknown approval_mode '{mode}'")));
        }
    }

    let mut seen_params: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for param in &recipe.parameters {
        if !is_valid_param_name(&param.name) {
            return Err(invalid(format!(
                "invalid parameter name '{}': must match [A-Za-z_][A-Za-z0-9_-]*",
                param.name
            )));
        }
        if !seen_params.insert(param.name.as_str()) {
            return Err(invalid(format!(
                "duplicate parameter name '{}'",
                param.name
            )));
        }
        match param.param_type {
            ParameterType::Enum => {
                if param.values.is_empty() {
                    return Err(invalid(format!(
                        "enum parameter '{}' must declare at least one value",
                        param.name
                    )));
                }
            }
            _ => {
                if !param.values.is_empty() {
                    return Err(invalid(format!(
                        "parameter '{}' is not an enum but declares values",
                        param.name
                    )));
                }
            }
        }
        if let Some(default) = &param.default {
            canonicalize_value(param, default).map_err(|e| match e {
                RecipeError::InvalidParamValue { reason, .. } => invalid(format!(
                    "invalid default for parameter '{}': {reason}",
                    param.name
                )),
                other => other,
            })?;
        }
    }

    let mut seen_servers: std::collections::HashSet<String> = std::collections::HashSet::new();
    for server in &recipe.mcp_servers {
        if let RecipeMcpServer::Inline(config) = server {
            let server_name = config.name.clone();
            if server_name.is_empty() {
                return Err(invalid("inline MCP server must have a name".into()));
            }
            if !seen_servers.insert(server_name.clone()) {
                return Err(invalid(format!(
                    "duplicate inline MCP server name '{server_name}'"
                )));
            }
        }
    }

    for sub in &recipe.sub_recipes {
        if sub.recipe.trim().is_empty() {
            return Err(invalid("sub-recipe reference must not be empty".into()));
        }
    }

    Ok(())
}

fn is_valid_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Canonicalize a raw parameter value according to its declared type.
fn canonicalize_value(param: &RecipeParameter, raw: &str) -> Result<String, RecipeError> {
    let invalid = |value: String, reason: String| RecipeError::InvalidParamValue {
        recipe: param.name.clone(),
        param: param.name.clone(),
        value,
        reason,
    };
    match param.param_type {
        ParameterType::String => Ok(raw.to_string()),
        ParameterType::Number => {
            let trimmed = raw.trim();
            match trimmed.parse::<f64>() {
                Ok(n) if n.is_finite() => Ok(trimmed.to_string()),
                Ok(_) => Err(invalid(raw.to_string(), "must be a finite number".into())),
                Err(_) => Err(invalid(raw.to_string(), "must be a number".into())),
            }
        }
        ParameterType::Boolean => {
            let lowered = raw.trim().to_ascii_lowercase();
            match lowered.as_str() {
                "true" | "1" | "yes" => Ok("true".into()),
                "false" | "0" | "no" => Ok("false".into()),
                _ => Err(invalid(raw.to_string(), "must be a boolean".into())),
            }
        }
        ParameterType::Enum => {
            if param.values.iter().any(|v| v == raw) {
                Ok(raw.to_string())
            } else {
                Err(invalid(
                    raw.to_string(),
                    format!("must be one of: {}", param.values.join(", ")),
                ))
            }
        }
    }
}

/// Resolve supplied parameter values against a recipe's declared parameters.
///
/// - `Strict`: rejects supplied keys that are not declared; every declared
///   parameter resolves to a canonicalized value (supplied value, then
///   default, then `""` for optional parameters); missing required parameters
///   are an error. Only declared parameters are returned.
/// - `Legacy`: starts from `supplied.clone()`, fills declared defaults when
///   absent, errors only for missing required parameters, never inserts `""`
///   for an unresolved optional parameter, and keeps undeclared supplied keys.
pub fn resolve_parameters(
    recipe: &Recipe,
    supplied: &HashMap<String, String>,
    policy: RenderPolicy,
) -> Result<HashMap<String, String>, RecipeError> {
    match policy {
        RenderPolicy::Strict => {
            let declared: std::collections::HashSet<&str> =
                recipe.parameters.iter().map(|p| p.name.as_str()).collect();
            for key in supplied.keys() {
                if !declared.contains(key.as_str()) {
                    return Err(RecipeError::UnknownParam {
                        recipe: recipe.title.clone(),
                        param: key.clone(),
                    });
                }
            }
            let mut resolved = HashMap::with_capacity(recipe.parameters.len());
            for param in &recipe.parameters {
                let raw = match supplied.get(&param.name) {
                    Some(value) => Some(value.clone()),
                    None => param.default.clone(),
                };
                match raw {
                    Some(raw) => {
                        let value = canonicalize_value(param, &raw).map_err(|e| match e {
                            RecipeError::InvalidParamValue { value, reason, .. } => {
                                RecipeError::InvalidParamValue {
                                    recipe: recipe.title.clone(),
                                    param: param.name.clone(),
                                    value,
                                    reason,
                                }
                            }
                            other => other,
                        })?;
                        resolved.insert(param.name.clone(), value);
                    }
                    None if param.required => {
                        return Err(RecipeError::MissingRequiredParam {
                            recipe: recipe.title.clone(),
                            param: param.name.clone(),
                        });
                    }
                    None => {
                        resolved.insert(param.name.clone(), String::new());
                    }
                }
            }
            Ok(resolved)
        }
        RenderPolicy::Legacy => {
            let mut resolved = supplied.clone();
            for param in &recipe.parameters {
                if !resolved.contains_key(&param.name) {
                    if let Some(default) = &param.default {
                        resolved.insert(param.name.clone(), default.clone());
                    } else if param.required {
                        return Err(RecipeError::MissingRequiredParam {
                            recipe: recipe.title.clone(),
                            param: param.name.clone(),
                        });
                    }
                }
            }
            Ok(resolved)
        }
    }
}

/// Render a template by a single left-to-right scan.
///
/// Each `{{ ... }}` token is resolved once against `resolved`; the resolved
/// value is appended verbatim and never rescanned, so a value containing
/// `{{other}}` is emitted literally. In `Strict` mode an unresolved key is an
/// `UnknownParam` error and an unterminated `{{` is an `Invalid` error; in
/// `Legacy` mode unresolved tokens are kept literal.
pub fn render_template(
    template: &str,
    resolved: &HashMap<String, String>,
    policy: RenderPolicy,
    recipe_name: &str,
) -> Result<String, RecipeError> {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            // Find the closing `}}` after the opening `{{`.
            match template[i + 2..].find("}}") {
                Some(rel) => {
                    let inner_start = i + 2;
                    let inner_end = inner_start + rel;
                    let key = template[inner_start..inner_end].trim();
                    match resolved.get(key) {
                        Some(value) => out.push_str(value),
                        None => match policy {
                            RenderPolicy::Strict => {
                                return Err(RecipeError::UnknownParam {
                                    recipe: recipe_name.to_string(),
                                    param: key.to_string(),
                                });
                            }
                            RenderPolicy::Legacy => {
                                out.push_str(&template[i..inner_end + 2]);
                            }
                        },
                    }
                    i = inner_end + 2;
                }
                None => {
                    return Err(RecipeError::Invalid {
                        recipe: recipe_name.to_string(),
                        message: format!("unterminated '{{{{' in template: {template:?}"),
                    });
                }
            }
        } else {
            // Copy one character verbatim (handles multi-byte UTF-8 safely).
            let c = template[i..].chars().next().expect("in bounds");
            out.push(c);
            i += c.len_utf8();
        }
    }
    Ok(out)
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

/// Load and parse a recipe file, rejecting files larger than
/// [`MAX_RECIPE_FILE_BYTES`].
pub fn load_recipe_file(path: &Path) -> Result<Recipe, RecipeError> {
    let metadata = std::fs::metadata(path).map_err(|e| RecipeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    if metadata.len() > MAX_RECIPE_FILE_BYTES {
        return Err(RecipeError::Invalid {
            recipe: path.display().to_string(),
            message: format!(
                "recipe file exceeds the maximum size of {MAX_RECIPE_FILE_BYTES} bytes"
            ),
        });
    }
    let raw = std::fs::read_to_string(path).map_err(|e| RecipeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    parse_recipe_yaml(&raw, path)
}

/// Discover all valid recipes in `<workspace_root>/.hypercode/recipes`,
/// sorted by title. Invalid files are skipped with a warning on stderr.
pub fn discover_recipes(workspace_root: &Path) -> Vec<Recipe> {
    let dir = workspace_root.join(".hypercode/recipes");
    let mut paths: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => return vec![],
    };
    paths.sort();
    let mut recipes: Vec<Recipe> = paths
        .iter()
        .filter_map(|path| match load_recipe_file(path) {
            Ok(recipe) => Some(recipe),
            Err(e) => {
                eprintln!("warning: skipping recipe '{}': {e}", path.display());
                None
            }
        })
        .collect();
    recipes.sort_by(|a, b| a.title.cmp(&b.title));
    recipes
}

/// Find a recipe by case-insensitive title or file stem of its source path.
pub fn find_recipe(workspace_root: &Path, name: &str) -> Option<Recipe> {
    let lowered = name.to_ascii_lowercase();
    discover_recipes(workspace_root).into_iter().find(|recipe| {
        recipe.title.to_ascii_lowercase() == lowered
            || recipe
                .source_path
                .as_ref()
                .and_then(|path| path.file_stem())
                .and_then(|stem| stem.to_str())
                .map(|stem| stem.to_ascii_lowercase() == lowered)
                .unwrap_or(false)
    })
}

/// Resolve a recipe spec to a file path. An absolute path or a
/// workspace-relative path that exists wins; otherwise try
/// `.hypercode/recipes/<spec>.yaml` then `.yml`.
pub fn resolve_recipe_path(workspace_root: &Path, spec: &str) -> Result<PathBuf, RecipeError> {
    let spec_path = PathBuf::from(spec);
    let candidate = if spec_path.is_absolute() {
        spec_path
    } else {
        workspace_root.join(&spec_path)
    };
    if candidate.is_file() {
        return Ok(candidate);
    }
    let dir = workspace_root.join(".hypercode/recipes");
    for ext in ["yaml", "yml"] {
        let candidate = dir.join(format!("{spec}.{ext}"));
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(RecipeError::NotFound(spec.to_string()))
}

/// Format a list of recipes for display.
pub fn format_recipe_list(recipes: &[Recipe]) -> String {
    if recipes.is_empty() {
        return "No recipes found in .hypercode/recipes/".to_string();
    }
    let mut out = String::from("Available recipes:\n");
    for recipe in recipes {
        let stem = recipe
            .source_path
            .as_ref()
            .and_then(|path| path.file_stem())
            .and_then(|stem| stem.to_str())
            .unwrap_or(&recipe.title);
        let params: Vec<&str> = recipe.parameters.iter().map(|p| p.name.as_str()).collect();
        out.push_str(&format!(
            "- {stem} ({} params: {}) — {}\n",
            recipe.parameters.len(),
            params.join(", "),
            recipe.description
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn param(
        name: &str,
        ty: ParameterType,
        required: bool,
        default: Option<&str>,
    ) -> RecipeParameter {
        RecipeParameter {
            name: name.into(),
            description: String::new(),
            param_type: ty,
            required,
            default: default.map(Into::into),
            values: vec![],
        }
    }

    fn recipe_with_params(parameters: Vec<RecipeParameter>) -> Recipe {
        Recipe {
            title: "r".into(),
            description: String::new(),
            model: None,
            approval_mode: None,
            instructions: "x".into(),
            parameters,
            mcp_servers: vec![],
            sub_recipes: vec![],
            source_path: None,
        }
    }

    #[test]
    fn test_resolve_defaults_and_required() {
        let r = recipe_with_params(vec![
            param("a", ParameterType::String, false, None),
            param("b", ParameterType::String, false, Some("bee")),
        ]);
        let got = resolve_parameters(&r, &HashMap::new(), RenderPolicy::Strict).unwrap();
        assert_eq!(got["a"], "");
        assert_eq!(got["b"], "bee");
    }

    #[test]
    fn test_resolve_missing_required_errors() {
        let r = recipe_with_params(vec![param("a", ParameterType::String, true, None)]);
        assert!(matches!(
            resolve_parameters(&r, &HashMap::new(), RenderPolicy::Strict),
            Err(RecipeError::MissingRequiredParam { .. })
        ));
    }

    #[test]
    fn test_number_boolean_enum_validation() {
        let r = recipe_with_params(vec![
            param("n", ParameterType::Number, true, None),
            param("b", ParameterType::Boolean, true, None),
            {
                let mut p = param("e", ParameterType::Enum, true, None);
                p.values = vec!["x".into(), "y".into()];
                p
            },
        ]);
        let ok = HashMap::from([
            ("n".into(), "3".into()),
            ("b".into(), "yes".into()),
            ("e".into(), "y".into()),
        ]);
        let got = resolve_parameters(&r, &ok, RenderPolicy::Strict).unwrap();
        assert_eq!(got["b"], "true");
        let bad = HashMap::from([
            ("n".into(), "three".into()),
            ("b".into(), "true".into()),
            ("e".into(), "y".into()),
        ]);
        assert!(matches!(
            resolve_parameters(&r, &bad, RenderPolicy::Strict),
            Err(RecipeError::InvalidParamValue { .. })
        ));
    }

    #[test]
    fn test_unknown_cli_param_errors_for_recipes() {
        let r = recipe_with_params(vec![]);
        let supplied = HashMap::from([("extra".to_string(), "1".to_string())]);
        assert!(matches!(
            resolve_parameters(&r, &supplied, RenderPolicy::Strict),
            Err(RecipeError::UnknownParam { .. })
        ));
    }

    #[test]
    fn test_legacy_optional_param_stays_literal() {
        let r = recipe_with_params(vec![param("name", ParameterType::String, false, None)]);
        let resolved = resolve_parameters(&r, &HashMap::new(), RenderPolicy::Legacy).unwrap();
        assert!(!resolved.contains_key("name"));
        let out = render_template("Hello {{name}}", &resolved, RenderPolicy::Legacy, "r").unwrap();
        assert_eq!(out, "Hello {{name}}");
    }

    #[test]
    fn test_render_single_pass_does_not_expand_value() {
        let resolved = HashMap::from([
            ("a".to_string(), "{{b}}".to_string()),
            ("b".to_string(), "X".to_string()),
        ]);
        assert_eq!(
            render_template("{{a}}", &resolved, RenderPolicy::Strict, "r").unwrap(),
            "{{b}}"
        );
    }

    #[test]
    fn test_render_whitespace_in_braces() {
        let resolved = HashMap::from([("a".to_string(), "X".to_string())]);
        assert_eq!(
            render_template("{{ a }}", &resolved, RenderPolicy::Strict, "r").unwrap(),
            "X"
        );
    }

    #[test]
    fn test_render_strict_unknown_placeholder_errors() {
        assert!(matches!(
            render_template("{{nope}}", &HashMap::new(), RenderPolicy::Strict, "r"),
            Err(RecipeError::UnknownParam { .. })
        ));
    }

    #[test]
    fn test_parse_full_recipe() {
        let raw = r#"
title: PR review
description: Review a PR
model: claude-sonnet-4
approval_mode: smart
instructions: "Review {{pr}}"
parameters:
  - name: pr
    type: number
    required: true
  - name: focus
    type: enum
    values: [security, all]
    default: all
mcp_servers:
  - github
sub_recipes:
  - recipe: lint.yaml
    parameters: { pr: "{{pr}}" }
"#;
        let recipe = parse_recipe_yaml(raw, std::path::Path::new("r.yaml")).unwrap();
        assert_eq!(recipe.title, "PR review");
        assert_eq!(recipe.parameters[1].default.as_deref(), Some("all"));
        assert_eq!(recipe.parameters[0].param_type, ParameterType::Number);
        assert_eq!(recipe.sub_recipes[0].parameters["pr"], "{{pr}}");
    }

    #[test]
    fn test_parse_prompt_alias() {
        let recipe =
            parse_recipe_yaml("title: t\nprompt: hello\n", std::path::Path::new("r.yaml")).unwrap();
        assert_eq!(recipe.instructions, "hello");
    }

    #[test]
    fn test_parse_params_alias_and_scalar_defaults() {
        let recipe = parse_recipe_yaml(
            "title: t\nprompt: hi\nparams:\n  - name: n\n    type: number\n    default: 3\n",
            std::path::Path::new("r.yaml"),
        )
        .unwrap();
        assert_eq!(recipe.parameters[0].default.as_deref(), Some("3"));
    }

    #[test]
    fn test_parse_missing_title_fails() {
        assert!(parse_recipe_yaml("prompt: hi\n", std::path::Path::new("r.yaml")).is_err());
    }

    #[test]
    fn test_parse_missing_instructions_fails() {
        assert!(parse_recipe_yaml("title: t\n", std::path::Path::new("r.yaml")).is_err());
    }

    #[test]
    fn test_parse_malformed_yaml_reports_path() {
        let err =
            parse_recipe_yaml("title: [unclosed\n", std::path::Path::new("bad.yaml")).unwrap_err();
        assert!(err.to_string().contains("bad.yaml"), "{err}");
    }

    #[test]
    fn test_discover_recipes_yaml_and_yml() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.yaml"), "title: Alpha\ninstructions: do a\n").unwrap();
        std::fs::write(dir.join("b.yml"), "title: Beta\ninstructions: do b\n").unwrap();
        std::fs::write(dir.join("ignore.txt"), "nope").unwrap();
        let recipes = discover_recipes(tmp.path());
        assert_eq!(
            recipes.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
            vec!["Alpha", "Beta"]
        );
    }

    #[test]
    fn test_find_recipe_by_stem_and_title() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pr-review.yaml"),
            "title: PR Review\ninstructions: x\n",
        )
        .unwrap();
        assert!(find_recipe(tmp.path(), "pr-review").is_some());
        assert!(find_recipe(tmp.path(), "PR Review").is_some());
        assert!(find_recipe(tmp.path(), "missing").is_none());
    }

    #[test]
    fn test_resolve_recipe_path_by_name_and_file() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.yaml");
        std::fs::write(&file, "title: X\ninstructions: x\n").unwrap();
        assert_eq!(resolve_recipe_path(tmp.path(), "x").unwrap(), file);
        assert_eq!(
            resolve_recipe_path(tmp.path(), ".hypercode/recipes/x.yaml").unwrap(),
            file
        );
        assert!(matches!(
            resolve_recipe_path(tmp.path(), "nope"),
            Err(RecipeError::NotFound(_))
        ));
    }

    #[test]
    fn test_load_recipe_rejects_oversize_file() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("big.yaml");
        std::fs::write(&file, "a".repeat(MAX_RECIPE_FILE_BYTES as usize + 1)).unwrap();
        assert!(load_recipe_file(&file).is_err());
    }

    #[test]
    fn test_format_recipe_list() {
        let recipes = vec![parse_recipe_yaml(
            "title: A\ndescription: d\ninstructions: x\nparameters:\n  - name: p\n",
            Path::new("a.yaml"),
        )
        .unwrap()];
        let out = format_recipe_list(&recipes);
        assert!(
            out.contains("A") && out.contains("p") && out.contains("d"),
            "{out}"
        );
    }
}
