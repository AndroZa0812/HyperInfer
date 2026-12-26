//! Portable YAML recipes: `.hypercode/recipes/*.{yaml,yml}`.
//!
//! A recipe packages instructions, typed parameters, optional model/approval
//! overrides, recipe-scoped MCP servers, and composable sub-recipes.

use crate::mcp::config::{
    validate_server_name, validate_transport, McpFileConfig, McpServerConfig,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
            canonicalize_value(param, default, &recipe.title).map_err(|e| match e {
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
fn canonicalize_value(
    param: &RecipeParameter,
    raw: &str,
    recipe_title: &str,
) -> Result<String, RecipeError> {
    let invalid = |value: String, reason: String| RecipeError::InvalidParamValue {
        recipe: recipe_title.to_string(),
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
                        let value = canonicalize_value(param, &raw, &recipe.title)?;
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
                None => match policy {
                    RenderPolicy::Strict => {
                        return Err(RecipeError::Invalid {
                            recipe: recipe_name.to_string(),
                            message: format!("unterminated '{{{{' in template: {template:?}"),
                        });
                    }
                    RenderPolicy::Legacy => {
                        // Keep the rest literal for workflow compatibility
                        // (e.g. `{{` inside a prompt's code snippet).
                        out.push_str(&template[i..]);
                        break;
                    }
                },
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
    // `join` keeps an absolute path absolute.
    let candidate = workspace_root.join(&spec_path);
    if candidate.is_file() {
        return Ok(candidate);
    }
    let dir = workspace_root.join(".hypercode/recipes");
    let named = dir.join(&spec_path);
    if named.is_file() {
        return Ok(named);
    }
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

/// Maximum number of recipe files in one composition chain.
pub const MAX_RECIPE_DEPTH: usize = 8;

/// One executable stage produced by expanding a recipe tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeStage {
    pub recipe_title: String,
    pub source_path: Option<PathBuf>,
    pub instructions: String,
    pub model: Option<String>,
    pub approval_mode: Option<String>,
}

struct ResolvedTree {
    stages: Vec<RecipeStage>,
    recipes: Vec<Recipe>,
}

/// Expand `root` and its sub-recipes into ordered stages.
pub fn resolve_stages(
    root: &Recipe,
    supplied: &HashMap<String, String>,
    workspace_root: &Path,
) -> Result<Vec<RecipeStage>, RecipeError> {
    Ok(walk_recipe(root, supplied, workspace_root)?.stages)
}

fn walk_recipe(
    root: &Recipe,
    supplied: &HashMap<String, String>,
    workspace_root: &Path,
) -> Result<ResolvedTree, RecipeError> {
    let workspace_canon = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let root_canon = root
        .source_path
        .as_ref()
        .and_then(|path| path.canonicalize().ok());
    let allowed_root = match root_canon {
        Some(ref path) if path.starts_with(&workspace_canon) => workspace_canon,
        Some(ref path) => path.parent().unwrap_or(&workspace_canon).to_path_buf(),
        None => workspace_canon,
    };

    let mut stack = Vec::new();
    if let Some(path) = root_canon {
        stack.push(path);
    }

    let mut tree = ResolvedTree {
        stages: Vec::new(),
        recipes: Vec::new(),
    };
    walk_one(
        root,
        supplied,
        root.model.as_deref(),
        root.approval_mode.as_deref(),
        &allowed_root,
        &mut stack,
        &mut tree,
    )?;
    Ok(tree)
}

#[allow(clippy::too_many_arguments)]
fn walk_one(
    recipe: &Recipe,
    supplied: &HashMap<String, String>,
    root_model: Option<&str>,
    root_approval: Option<&str>,
    allowed_root: &Path,
    stack: &mut Vec<PathBuf>,
    tree: &mut ResolvedTree,
) -> Result<(), RecipeError> {
    validate_recipe(recipe)?;
    let resolved = resolve_parameters(recipe, supplied, RenderPolicy::Strict)?;
    let instructions = render_template(
        &recipe.instructions,
        &resolved,
        RenderPolicy::Strict,
        &recipe.title,
    )?;

    tree.stages.push(RecipeStage {
        recipe_title: recipe.title.clone(),
        source_path: recipe.source_path.clone(),
        instructions,
        model: root_model
            .map(str::to_string)
            .or_else(|| recipe.model.clone()),
        approval_mode: root_approval
            .map(str::to_string)
            .or_else(|| recipe.approval_mode.clone()),
    });
    tree.recipes.push(recipe.clone());

    for sub in &recipe.sub_recipes {
        let parent_path = recipe
            .source_path
            .as_ref()
            .ok_or_else(|| RecipeError::Invalid {
                recipe: recipe.title.clone(),
                message: "recipe declares sub_recipes but has no source path".to_string(),
            })?;
        let child_path = resolve_sub_recipe_path(parent_path, &sub.recipe, allowed_root)?;

        if stack.contains(&child_path) {
            return Err(RecipeError::CycleDetected {
                chain: chain_with(stack, &child_path),
            });
        }
        if stack.len() >= MAX_RECIPE_DEPTH {
            return Err(RecipeError::MaxDepthExceeded {
                max: MAX_RECIPE_DEPTH,
                chain: chain_with(stack, &child_path),
            });
        }

        let child = load_recipe_file(&child_path)?;
        let child_declared: HashSet<&str> = child
            .parameters
            .iter()
            .map(|param| param.name.as_str())
            .collect();

        // Inherited values are filtered to what the child declares; explicit
        // sub_recipe parameters must be declared by the child.
        let mut child_supplied: HashMap<String, String> = resolved
            .iter()
            .filter(|(key, _)| child_declared.contains(key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        for (key, raw) in &sub.parameters {
            if !child_declared.contains(key.as_str()) {
                return Err(RecipeError::Invalid {
                    recipe: child.title.clone(),
                    message: format!(
                        "sub_recipe parameter '{key}' is not declared by recipe '{}'",
                        child.title
                    ),
                });
            }
            let rendered = render_template(raw, &resolved, RenderPolicy::Strict, &recipe.title)?;
            child_supplied.insert(key.clone(), rendered);
        }

        stack.push(child_path);
        walk_one(
            &child,
            &child_supplied,
            root_model,
            root_approval,
            allowed_root,
            stack,
            tree,
        )?;
        stack.pop();
    }

    Ok(())
}

fn chain_with(stack: &[PathBuf], next: &Path) -> String {
    stack
        .iter()
        .map(|path| path.display().to_string())
        .chain(std::iter::once(next.display().to_string()))
        .collect::<Vec<_>>()
        .join(" -> ")
}

fn resolve_sub_recipe_path(
    parent_path: &Path,
    reference: &str,
    allowed_root: &Path,
) -> Result<PathBuf, RecipeError> {
    let reference_path = Path::new(reference);
    if reference_path.is_absolute() {
        return Err(RecipeError::Invalid {
            recipe: parent_path.display().to_string(),
            message: format!("sub_recipe '{reference}' must be a relative path"),
        });
    }

    let base = parent_path.parent().unwrap_or_else(|| Path::new("."));
    let mut candidate = base.join(reference_path);
    if !candidate.is_file() && candidate.extension().is_none() {
        let yaml = candidate.with_extension("yaml");
        let yml = candidate.with_extension("yml");
        candidate = if yaml.is_file() {
            yaml
        } else if yml.is_file() {
            yml
        } else {
            candidate
        };
    }

    let canonical = candidate.canonicalize().map_err(|e| RecipeError::Io {
        path: candidate.display().to_string(),
        message: e.to_string(),
    })?;
    if !canonical.starts_with(allowed_root) {
        return Err(RecipeError::PathEscape {
            path: canonical.display().to_string(),
        });
    }
    Ok(canonical)
}

/// A fully expanded recipe run: ordered stages plus the MCP servers they need.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipePlan {
    pub title: String,
    pub stages: Vec<RecipeStage>,
    pub mcp_servers: Vec<McpServerConfig>,
    pub mcp_server_names: Vec<String>,
}

/// Merge a recipe tree's MCP requirements over the workspace MCP config.
///
/// Returns the touched servers (sorted by name) and their names. Nothing is
/// persisted to disk.
pub fn merge_mcp_overlay(
    workspace_root: &Path,
    recipes: &[Recipe],
) -> Result<(Vec<McpServerConfig>, Vec<String>), RecipeError> {
    let base = McpFileConfig::load_for_workspace(workspace_root);
    let mut merged: HashMap<String, McpServerConfig> = base
        .servers
        .into_iter()
        .map(|server| (server.name.clone(), server))
        .collect();
    let mut touched: HashSet<String> = HashSet::new();

    for recipe in recipes {
        for entry in &recipe.mcp_servers {
            match entry {
                RecipeMcpServer::Reference(name) => {
                    let server = merged
                        .get(name)
                        .ok_or_else(|| RecipeError::UnknownMcpServer {
                            recipe: recipe.title.clone(),
                            server: name.clone(),
                        })?;
                    if !server.enabled {
                        return Err(RecipeError::DisabledMcpServer {
                            recipe: recipe.title.clone(),
                            server: name.clone(),
                        });
                    }
                    touched.insert(name.clone());
                }
                RecipeMcpServer::Inline(config) => {
                    validate_server_name(&config.name).map_err(|message| RecipeError::Invalid {
                        recipe: recipe.title.clone(),
                        message,
                    })?;
                    validate_transport(&config.transport).map_err(|message| {
                        RecipeError::Invalid {
                            recipe: recipe.title.clone(),
                            message,
                        }
                    })?;
                    if !config.enabled {
                        return Err(RecipeError::Invalid {
                            recipe: recipe.title.clone(),
                            message: format!("inline MCP server '{}' must be enabled", config.name),
                        });
                    }
                    merged.insert(config.name.clone(), config.clone());
                    touched.insert(config.name.clone());
                }
            }
        }
    }

    let mut names: Vec<String> = touched.into_iter().collect();
    names.sort();
    let servers = names
        .iter()
        .filter_map(|name| merged.get(name).cloned())
        .collect();
    Ok((servers, names))
}

/// Resolve a recipe tree and its MCP overlay into an executable plan.
pub fn build_plan(
    root: &Recipe,
    supplied: &HashMap<String, String>,
    workspace_root: &Path,
) -> Result<RecipePlan, RecipeError> {
    validate_recipe(root)?;
    let tree = walk_recipe(root, supplied, workspace_root)?;
    let (mcp_servers, mcp_server_names) = merge_mcp_overlay(workspace_root, &tree.recipes)?;
    Ok(RecipePlan {
        title: root.title.clone(),
        stages: tree.stages,
        mcp_servers,
        mcp_server_names,
    })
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
    fn test_render_legacy_unterminated_braces_stay_literal() {
        let resolved = HashMap::new();
        assert_eq!(
            render_template("code {{ not closed", &resolved, RenderPolicy::Legacy, "r").unwrap(),
            "code {{ not closed"
        );
        assert!(matches!(
            render_template("code {{ not closed", &resolved, RenderPolicy::Strict, "r"),
            Err(RecipeError::Invalid { .. })
        ));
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
        assert_eq!(resolve_recipe_path(tmp.path(), "x.yaml").unwrap(), file);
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

    #[test]
    fn test_resolve_stages_pre_order() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("child.yaml"),
            "title: Child\ninstructions: child {{x}}\nparameters:\n  - name: x\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("root.yaml"),
            "title: Root\ninstructions: root\nsub_recipes:\n  - recipe: child.yaml\n    parameters: { x: \"from-root\" }\n",
        )
        .unwrap();
        let root = load_recipe_file(&dir.join("root.yaml")).unwrap();
        let stages = resolve_stages(&root, &HashMap::new(), tmp.path()).unwrap();
        assert_eq!(
            stages
                .iter()
                .map(|stage| stage.instructions.as_str())
                .collect::<Vec<_>>(),
            vec!["root", "child from-root"]
        );
    }

    #[test]
    fn test_sub_recipe_inherits_filtered_params() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("child.yaml"),
            "title: Child\ninstructions: \"a={{a}} b={{b}}\"\nparameters:\n  - name: a\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("root.yaml"),
            "title: Root\ninstructions: root\nparameters:\n  - name: a\n  - name: b\nsub_recipes:\n  - recipe: child.yaml\n",
        )
        .unwrap();
        let root = load_recipe_file(&dir.join("root.yaml")).unwrap();
        let supplied = HashMap::from([("a".into(), "A".into()), ("b".into(), "B".into())]);
        let err = resolve_stages(&root, &supplied, tmp.path()).unwrap_err();
        assert!(
            matches!(err, RecipeError::UnknownParam { ref param, .. } if param == "b"),
            "{err:?}"
        );
    }

    #[test]
    fn test_explicit_sub_recipe_param_must_be_declared() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("child.yaml"),
            "title: Child\ninstructions: child\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("root.yaml"),
            "title: Root\ninstructions: root\nsub_recipes:\n  - recipe: child.yaml\n    parameters: { nope: \"1\" }\n",
        )
        .unwrap();
        let root = load_recipe_file(&dir.join("root.yaml")).unwrap();
        let err = resolve_stages(&root, &HashMap::new(), tmp.path()).unwrap_err();
        assert!(
            matches!(err, RecipeError::Invalid { ref message, .. } if message.contains("nope")),
            "{err:?}"
        );
    }

    #[test]
    fn test_cycle_detected() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.yaml"),
            "title: A\ninstructions: a\nsub_recipes:\n  - recipe: b.yaml\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("b.yaml"),
            "title: B\ninstructions: b\nsub_recipes:\n  - recipe: a.yaml\n",
        )
        .unwrap();
        let root = load_recipe_file(&dir.join("a.yaml")).unwrap();
        match resolve_stages(&root, &HashMap::new(), tmp.path()).unwrap_err() {
            RecipeError::CycleDetected { chain } => {
                assert!(
                    chain.contains("a.yaml") && chain.contains("b.yaml"),
                    "{chain}"
                );
            }
            other => panic!("expected CycleDetected, got {other:?}"),
        }
    }

    #[test]
    fn test_max_depth_exceeded() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..9 {
            let body = if i == 8 {
                format!("title: R{i}\ninstructions: end\n")
            } else {
                format!(
                    "title: R{i}\ninstructions: s{i}\nsub_recipes:\n  - recipe: r{}.yaml\n",
                    i + 1
                )
            };
            std::fs::write(dir.join(format!("r{i}.yaml")), body).unwrap();
        }
        let root = load_recipe_file(&dir.join("r0.yaml")).unwrap();
        assert!(matches!(
            resolve_stages(&root, &HashMap::new(), tmp.path()),
            Err(RecipeError::MaxDepthExceeded { max: 8, .. })
        ));
    }

    #[test]
    fn test_sub_recipe_path_escape_rejected() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        let dir = workspace.join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            tmp.path().join("outside.yaml"),
            "title: Out\ninstructions: out\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("root.yaml"),
            "title: Root\ninstructions: root\nsub_recipes:\n  - recipe: ../../../outside.yaml\n",
        )
        .unwrap();
        let root = load_recipe_file(&dir.join("root.yaml")).unwrap();
        assert!(matches!(
            resolve_stages(&root, &HashMap::new(), &workspace),
            Err(RecipeError::PathEscape { .. })
        ));

        std::fs::write(
            dir.join("abs.yaml"),
            "title: Abs\ninstructions: abs\nsub_recipes:\n  - recipe: /etc/passwd\n",
        )
        .unwrap();
        let abs = load_recipe_file(&dir.join("abs.yaml")).unwrap();
        assert!(matches!(
            resolve_stages(&abs, &HashMap::new(), &workspace),
            Err(RecipeError::Invalid { .. })
        ));
    }

    fn write_mcp(root: &Path, servers: serde_json::Value) {
        std::fs::create_dir_all(root.join(".hypercode")).unwrap();
        std::fs::write(
            root.join(".hypercode/mcp.json"),
            serde_json::json!({ "catalog_mode": true, "servers": servers }).to_string(),
        )
        .unwrap();
    }

    fn http_server(name: &str, enabled: bool) -> serde_json::Value {
        serde_json::json!({
            "name": name,
            "transport": { "type": "streamable_http", "url": "https://example.com/mcp" },
            "enabled": enabled
        })
    }

    #[test]
    fn test_mcp_reference_resolves() {
        let tmp = TempDir::new().unwrap();
        write_mcp(tmp.path(), serde_json::json!([http_server("github", true)]));
        let recipe = parse_recipe_yaml(
            "title: r\ninstructions: x\nmcp_servers: [github]\n",
            Path::new("r.yaml"),
        )
        .unwrap();
        let (servers, names) = merge_mcp_overlay(tmp.path(), &[recipe]).unwrap();
        assert_eq!(names, vec!["github"]);
        assert_eq!(servers[0].name, "github");
    }

    #[test]
    fn test_mcp_reference_missing_errors() {
        let tmp = TempDir::new().unwrap();
        write_mcp(tmp.path(), serde_json::json!([]));
        let recipe = parse_recipe_yaml(
            "title: r\ninstructions: x\nmcp_servers: [nope]\n",
            Path::new("r.yaml"),
        )
        .unwrap();
        assert!(matches!(
            merge_mcp_overlay(tmp.path(), &[recipe]),
            Err(RecipeError::UnknownMcpServer { ref server, .. }) if server == "nope"
        ));
    }

    #[test]
    fn test_mcp_reference_disabled_errors() {
        let tmp = TempDir::new().unwrap();
        write_mcp(tmp.path(), serde_json::json!([http_server("off", false)]));
        let recipe = parse_recipe_yaml(
            "title: r\ninstructions: x\nmcp_servers: [off]\n",
            Path::new("r.yaml"),
        )
        .unwrap();
        assert!(matches!(
            merge_mcp_overlay(tmp.path(), &[recipe]),
            Err(RecipeError::DisabledMcpServer { ref server, .. }) if server == "off"
        ));
    }

    #[test]
    fn test_inline_mcp_overrides_by_name_without_disk_write() {
        let tmp = TempDir::new().unwrap();
        // Isolate from the developer's global ~/.hypercode/mcp.json.
        let _home = crate::mcp::config::TestHomeGuard::new(&tmp);
        write_mcp(tmp.path(), serde_json::json!([http_server("db", true)]));
        let raw = "title: r\ninstructions: x\nmcp_servers:\n  - name: db\n    transport:\n      type: stdio\n      command: echo\n";
        let recipe = parse_recipe_yaml(raw, Path::new("r.yaml")).unwrap();
        let (servers, _) = merge_mcp_overlay(tmp.path(), &[recipe]).unwrap();
        assert!(matches!(
            servers[0].transport,
            crate::mcp::config::McpTransport::Stdio { .. }
        ));
        let on_disk = McpFileConfig::load_for_workspace(tmp.path());
        assert!(matches!(
            on_disk.servers[0].transport,
            crate::mcp::config::McpTransport::StreamableHttp { .. }
        ));
    }

    #[test]
    fn test_inline_mcp_disabled_rejected() {
        let tmp = TempDir::new().unwrap();
        let raw = "title: r\ninstructions: x\nmcp_servers:\n  - name: off\n    enabled: false\n    transport:\n      type: stdio\n      command: echo\n";
        let recipe = parse_recipe_yaml(raw, Path::new("r.yaml")).unwrap();
        assert!(matches!(
            merge_mcp_overlay(tmp.path(), &[recipe]),
            Err(RecipeError::Invalid { ref message, .. }) if message.contains("enabled")
        ));
    }

    #[test]
    fn test_build_plan_carries_stages_and_servers() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".hypercode/recipes");
        std::fs::create_dir_all(&dir).unwrap();
        write_mcp(tmp.path(), serde_json::json!([http_server("github", true)]));
        std::fs::write(
            dir.join("child.yaml"),
            "title: Child\ninstructions: child\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("root.yaml"),
            "title: Root\ninstructions: root\nmcp_servers: [github]\nsub_recipes:\n  - recipe: child.yaml\n",
        )
        .unwrap();
        let root = load_recipe_file(&dir.join("root.yaml")).unwrap();
        let plan = build_plan(&root, &HashMap::new(), tmp.path()).unwrap();
        assert_eq!(plan.stages.len(), 2);
        assert_eq!(plan.mcp_server_names, vec!["github"]);
    }
}
