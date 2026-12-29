//! Core Tool trait, execution context, and registry for HyperCode.

use crate::output_filter::{OutputFilterConfig, SessionFilterStats};
use crate::sandbox::{CommandRunner, HostRunner, SandboxPolicy};
use async_trait::async_trait;
use hyperinfer_core::{ToolCall, ToolDefinition};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Execution context passed to every tool invocation.
#[derive(Clone)]
pub struct ToolContext {
    /// Root directory of the workspace. Tools are confined to this directory.
    pub workspace_root: PathBuf,
    /// Default timeout for shell commands.
    pub command_timeout: Duration,
    /// Security and sandbox policy for command execution.
    pub sandbox_policy: SandboxPolicy,
    /// Pluggable command execution backend (e.g. `OpenShellRunner` or `HostRunner`).
    pub command_runner: Arc<dyn CommandRunner>,
    /// Token to cancel the current turn (propagated to tool execution).
    pub cancel_token: CancellationToken,
    /// Output filtering configuration for bash tool results.
    pub output_filter_config: OutputFilterConfig,
    /// Session-wide filter statistics.
    pub filter_stats: Arc<SessionFilterStats>,
    /// Metadata directories that are read-only / approval-gated for writes.
    pub protected_paths: Vec<PathBuf>,
    /// Narrowly scoped override set by `Agent` only for a single explicitly approved
    /// tool call targeting a protected metadata path. Defaults to `false`.
    pub allow_protected_writes: bool,
    /// Optional LSP manager for diagnostics.
    pub lsp: Option<Arc<crate::lsp::LspManager>>,
    /// Optional subagent runtime for parallel delegation.
    pub subagent_runtime: Option<Arc<crate::tools::subagent::SubagentRuntime>>,
    /// Shared live execution plan state (updated by `update_plan` tool).
    pub plan_state: Arc<std::sync::Mutex<Option<crate::plan::PlanState>>>,
    /// Optional callback fired whenever `update_plan` updates `plan_state`.
    pub on_plan_updated: Option<crate::plan::PlanUpdateCallback>,
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("workspace_root", &self.workspace_root)
            .field("command_timeout", &self.command_timeout)
            .field("sandbox_policy", &self.sandbox_policy)
            .field("command_runner", &self.command_runner.name())
            .field("output_filter_config", &self.output_filter_config)
            .field("protected_paths", &self.protected_paths)
            .finish()
    }
}

impl ToolContext {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let root = workspace_root.into();
        let canonical = std::fs::canonicalize(&root).unwrap_or(root);
        let sandbox_policy = SandboxPolicy::restricted_for_workspace(&canonical);
        let protected_paths = vec![canonical.join(".git"), canonical.join(".hypercode")];
        Self {
            lsp: None,
            subagent_runtime: None,
            plan_state: Arc::new(std::sync::Mutex::new(None)),
            on_plan_updated: None,
            workspace_root: canonical,
            command_timeout: Duration::from_secs(30),
            sandbox_policy,
            command_runner: Arc::new(HostRunner),
            cancel_token: CancellationToken::new(),
            output_filter_config: OutputFilterConfig::default(),
            filter_stats: Arc::new(SessionFilterStats::default()),
            protected_paths,
            allow_protected_writes: false,
        }
    }

    pub fn with_cancel_token(mut self, token: CancellationToken) -> Self {
        self.cancel_token = token;
        self
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    pub fn with_sandbox_policy(mut self, policy: SandboxPolicy) -> Self {
        self.sandbox_policy = policy;
        self
    }

    pub fn with_command_runner<R: CommandRunner + 'static>(mut self, runner: R) -> Self {
        self.command_runner = Arc::new(runner);
        self
    }

    pub fn with_output_filter_config(mut self, config: OutputFilterConfig) -> Self {
        self.output_filter_config = config;
        self
    }

    pub fn with_protected_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.protected_paths = paths
            .into_iter()
            .map(|p| {
                if p.is_absolute() {
                    p
                } else {
                    self.workspace_root.join(p)
                }
            })
            .collect();
        self
    }

    /// Resolve a user/model-supplied path relative to `workspace_root`, rejecting
    /// any path that escapes outside `workspace_root`.
    pub fn resolve_path(&self, raw_path: &str) -> Result<PathBuf, String> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return Err("Path cannot be empty".to_string());
        }

        let input_path = Path::new(trimmed);
        let joined = if input_path.is_absolute() {
            input_path.to_path_buf()
        } else {
            self.workspace_root.join(input_path)
        };

        // Normalize `..` and `.` components lexically first so non-existent files
        // (e.g. for `write_file`) can still be validated against `workspace_root`.
        let mut normalized = PathBuf::new();
        for comp in joined.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !normalized.pop() {
                        return Err(format!("Path '{}' escapes workspace root", raw_path));
                    }
                }
                other => normalized.push(other.as_os_str()),
            }
        }

        // Walk up ancestors to find the deepest existing path on disk, canonicalize it
        // to resolve any intermediate symlinks (even when nested subdirectories do not
        // exist yet), and re-join the remaining non-existent tail components.
        let mut effective = normalized.clone();
        for ancestor in normalized.ancestors() {
            if ancestor.exists() {
                let canon_ancestor = std::fs::canonicalize(ancestor)
                    .map_err(|e| format!("Invalid path '{}': {}", raw_path, e))?;
                effective = match normalized.strip_prefix(ancestor) {
                    Ok(rel_tail) if !rel_tail.as_os_str().is_empty() => {
                        canon_ancestor.join(rel_tail)
                    }
                    _ => canon_ancestor,
                };
                break;
            }
        }

        if !effective.starts_with(&self.workspace_root) {
            return Err(format!(
                "Access denied: path '{}' resolves outside workspace root '{}'",
                raw_path,
                self.workspace_root.display()
            ));
        }

        Ok(effective)
    }

    /// Format an absolute workspace path as a clean relative path for display.
    pub fn to_relative_display(&self, path: &Path) -> String {
        path.strip_prefix(&self.workspace_root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    }

    /// Check whether a resolved path targets a protected metadata directory.
    pub fn is_protected_path(&self, resolved: &Path) -> bool {
        for p in &self.protected_paths {
            if resolved.starts_with(p) {
                return true;
            }
            if p.exists() {
                if let Ok(canon) = std::fs::canonicalize(p) {
                    if resolved.starts_with(&canon) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn with_allow_protected_writes(mut self, allow: bool) -> Self {
        self.allow_protected_writes = allow;
        self
    }

    pub fn with_lsp(mut self, lsp: Arc<crate::lsp::LspManager>) -> Self {
        self.lsp = Some(lsp);
        self
    }

    /// Attach the subagent runtime (root agents only; children never get one).
    pub fn with_subagent_runtime(
        mut self,
        runtime: Arc<crate::tools::subagent::SubagentRuntime>,
    ) -> Self {
        self.subagent_runtime = Some(runtime);
        self
    }

    /// Attach a shared plan state handle.
    pub fn with_plan_state(
        mut self,
        plan_state: Arc<std::sync::Mutex<Option<crate::plan::PlanState>>>,
    ) -> Self {
        self.plan_state = plan_state;
        self
    }

    /// Attach a callback invoked whenever `update_plan` updates the plan.
    pub fn with_on_plan_updated(mut self, callback: crate::plan::PlanUpdateCallback) -> Self {
        self.on_plan_updated = Some(callback);
        self
    }

    /// Resolve a path for writing, rejecting protected metadata directories
    /// unless `allow_protected_writes` was explicitly granted for this call.
    pub fn resolve_writable_path(&self, raw_path: &str) -> Result<PathBuf, String> {
        let resolved = self.resolve_path(raw_path)?;
        if !self.allow_protected_writes && self.is_protected_path(&resolved) {
            return Err(format!(
                "Write denied: path '{}' targets protected metadata directory",
                raw_path
            ));
        }
        Ok(resolved)
    }
}

/// Output returned by a tool execution.
///
/// Tool failures are captured with `is_error: true` rather than aborting the
/// agent loop so the LLM can inspect the error message and self-correct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: message.into(),
            is_error: true,
        }
    }
}

/// Trait implemented by every tool available to the HyperCode agent.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Unique tool identifier (e.g. `"read_file"`).
    fn name(&self) -> &str;

    /// Provider-agnostic JSON Schema definition sent to the LLM.
    fn definition(&self) -> ToolDefinition;

    /// Whether executing this tool mutates state or runs external commands,
    /// allowing an approval gate to prompt the user first.
    fn requires_approval(&self) -> bool {
        false
    }

    /// Whether this specific tool call requires approval, based on its arguments.
    /// Defaults to the static `requires_approval()` for backward compatibility.
    fn call_requires_approval(&self, _args: &serde_json::Value) -> bool {
        self.requires_approval()
    }

    /// Whether this tool call is safe to run in parallel with other tool calls.
    /// Defaults to the inverse of `call_requires_approval` (approval-gated calls
    /// are considered not parallel-safe).
    fn is_parallel_safe(&self, args: &serde_json::Value) -> bool {
        !self.call_requires_approval(args)
    }

    /// Execute the tool with parsed JSON arguments.
    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolOutput;
}

/// Thread-safe registry of tools exposed to the agent.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
        }
    }

    /// Create a registry pre-populated with HyperCode's standard coding tools:
    /// `read_file`, `write_file`, `edit_file`, `list_files`, `grep`, and `bash`.
    pub fn with_default_coding_tools() -> Self {
        let mut registry = Self::new();
        crate::tools::register_default_tools(&mut registry);
        registry
    }

    /// Registry with all default coding tools plus the subagent delegation tool.
    /// Used by root agents that should be able to spawn subagents.
    pub fn with_default_agent_tools() -> Self {
        let mut registry = Self::with_default_coding_tools();
        registry.register(crate::tools::subagent::InvokeSubagentTool);
        registry.register(crate::tools::subagent::ManageSubagentsTool);
        registry.register(crate::tools::skills::UseSkillTool);
        registry.register(crate::tools::skills::ListSkillsTool);
        registry.register(crate::tools::skills::SaveSkillTool);
        registry.register(crate::tools::plan::UpdatePlanTool);
        registry
    }

    /// Create a registry with read-only tools only: `read_file`, `grep`, `list_files`.
    /// Used for `explore` subagents that should not mutate the workspace.
    pub fn with_read_only_tools() -> Self {
        let mut registry = Self::new();
        registry.register(crate::tools::ReadFileTool);
        registry.register(crate::tools::GrepTool);
        registry.register(crate::tools::ListFilesTool);
        registry.register(crate::tools::skills::UseSkillTool);
        registry.register(crate::tools::skills::ListSkillsTool);
        registry.register(crate::tools::plan::UpdatePlanTool);
        registry
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) {
        self.tools.insert(tool.name().to_string(), Arc::new(tool));
    }

    pub fn register_arc(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn unregister(&mut self, name: &str) -> bool {
        self.tools.remove(name).is_some()
    }

    pub fn unregister_by_prefix(&mut self, prefix: &str) -> usize {
        let names: Vec<String> = self
            .tools
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        let count = names.len();
        for name in names {
            self.tools.remove(&name);
        }
        count
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Return all registered `ToolDefinition`s sorted deterministically by name.
    ///
    /// Deterministic ordering preserves LLM prompt prefix caching across turns.
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let mut defs: Vec<ToolDefinition> = self.tools.values().map(|t| t.definition()).collect();
        defs.sort_by(|a, b| a.name.cmp(&b.name));
        defs
    }

    /// Parse a `ToolCall`'s JSON arguments and execute the matching tool.
    pub async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> ToolOutput {
        let tool = match self.get(&call.name) {
            Some(t) => t,
            None => {
                return ToolOutput::error(format!(
                    "Error: unknown tool '{}'. Available tools: {}",
                    call.name,
                    self.available_tool_names().join(", ")
                ));
            }
        };

        let args: serde_json::Value = if call.arguments.trim().is_empty() {
            serde_json::json!({})
        } else {
            match serde_json::from_str(&call.arguments) {
                Ok(v) => v,
                Err(e) => {
                    return ToolOutput::error(format!(
                        "Error: invalid JSON arguments for tool '{}': {}",
                        call.name, e
                    ));
                }
            }
        };

        tool.execute(args, ctx).await
    }

    pub fn available_tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort();
        names
    }
}

/// Result of resolving a write path with staging awareness.
#[derive(Debug)]
pub struct ResolvedWrite {
    /// Path to read existing content from (live file on first edit; pending file otherwise).
    pub read_path: PathBuf,
    /// Final destination path for the write.
    pub write_path: PathBuf,
    /// User-facing notice when staging fired, else None.
    pub staged_notice: Option<String>,
}

/// Check if a filename stem is reserved for /skills subcommands.
pub fn is_reserved_skill_stem(stem: &str) -> bool {
    matches!(stem, "diff" | "approve" | "reject")
}

impl ToolContext {
    /// Resolve a path for writing with staging awareness.
    ///
    /// When the target is a direct `<stem>.md` child of `.hypercode/skills/` or
    /// `.hypercode/pending/skills/`, the write is staged to
    /// `.hypercode/pending/skills/<stem>.md`. Reserved stems (diff/approve/reject)
    /// are refused. The redirect fires regardless of `allow_protected_writes`.
    ///
    /// This method is side-effect-free: it does not create directories or write files.
    pub fn resolve_write_staged(&self, raw_path: &str) -> Result<ResolvedWrite, String> {
        let resolved = self.resolve_path(raw_path)?;

        // Check if this is a direct .md child of .hypercode/skills/ or .hypercode/pending/skills/
        let skills_dir = self.workspace_root.join(".hypercode/skills");
        let pending_dir = self.workspace_root.join(".hypercode/pending/skills");

        let (_target_dir, stem) = if let Ok(rel) = resolved.strip_prefix(&skills_dir) {
            (skills_dir.clone(), rel)
        } else if let Ok(rel) = resolved.strip_prefix(&pending_dir) {
            (pending_dir.clone(), rel)
        } else {
            // Not a skill write — delegate to existing resolution
            let result = self.resolve_writable_path(raw_path)?;
            return Ok(ResolvedWrite {
                read_path: result.clone(),
                write_path: result,
                staged_notice: None,
            });
        };

        // Must be a direct child (no subdirectories)
        if stem.components().count() != 1 {
            return Err(format!(
                "Write denied: path '{}' targets protected metadata directory",
                raw_path
            ));
        }

        // Must be a .md file
        if stem.extension().map(|e| e.to_string_lossy()) != Some("md".into()) {
            return Err(format!(
                "Write denied: path '{}' targets protected metadata directory",
                raw_path
            ));
        }

        // Extract stem name
        let stem_name = stem
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();

        // Check reserved stems
        if is_reserved_skill_stem(&stem_name) {
            return Err(format!(
                "Write denied: '{}' is a reserved skill name (used by /skills subcommands)",
                stem_name
            ));
        }

        // Build pending path
        let pending_path = pending_dir.join(stem);

        // Symlink guard: the DESTINATION must stay inside the workspace.
        // Walk pending_path's ancestors and canonicalize the deepest one
        // that exists on disk — covers .hypercode or .hypercode/pending
        // themselves being symlinks even before pending/skills is created
        // (create_dir_all would otherwise write through the symlink).
        // Fails closed on canonicalize errors of existing paths.
        {
            let deepest = pending_path
                .ancestors()
                .find(|a| a.exists())
                .map(|a| a.to_path_buf());
            if let Some(existing) = deepest {
                match std::fs::canonicalize(&existing) {
                    Ok(canon) => {
                        if !canon.starts_with(&self.workspace_root) {
                            return Err(format!(
                                "Write denied: path '{}' resolves outside workspace root via symlink",
                                raw_path
                            ));
                        }
                    }
                    Err(_) => {
                        return Err(format!(
                            "Write denied: path '{}' could not be canonicalized",
                            raw_path
                        ));
                    }
                }
            }
        }

        // Determine read path: if pending file exists, read from it; otherwise read from live
        let read_path = if pending_path.exists() {
            pending_path.clone()
        } else {
            resolved.clone()
        };

        let staged_notice = Some(format!(
            "staged to .hypercode/pending/skills/{}.md — user reviews via /skills diff|approve|reject",
            stem_name
        ));

        Ok(ResolvedWrite {
            read_path,
            write_path: pending_path,
            staged_notice,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{BashTool, ReadFileTool};
    use tempfile::TempDir;

    // --- Task 1: argument-aware approval and parallel-safety hooks ---

    /// A test tool that requires approval only for "write" mode.
    struct ArgAwareTool;
    #[async_trait]
    impl Tool for ArgAwareTool {
        fn name(&self) -> &str {
            "arg_aware"
        }
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "arg_aware".to_string(),
                description: "Test tool".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "mode": { "type": "string" }
                    }
                }),
            }
        }
        fn call_requires_approval(&self, args: &serde_json::Value) -> bool {
            args.get("mode")
                .and_then(|v| v.as_str())
                .map(|m| m == "write")
                .unwrap_or(false)
        }
        async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
            ToolOutput::success("ok")
        }
    }

    #[tokio::test]
    async fn test_call_requires_approval_defaults_to_static() {
        // A bare tool with no override keeps its requires_approval() answer for any args.
        let tool = BashTool;
        let args = serde_json::json!({ "command": "echo hi" });
        assert!(tool.call_requires_approval(&args));
    }

    #[tokio::test]
    async fn test_arg_aware_tool_overrides() {
        let tool = ArgAwareTool;
        let read_args = serde_json::json!({ "mode": "read" });
        let write_args = serde_json::json!({ "mode": "write" });
        assert!(!tool.call_requires_approval(&read_args));
        assert!(tool.call_requires_approval(&write_args));
    }

    #[tokio::test]
    async fn test_is_parallel_safe_defaults_inverse() {
        // Default: parallel-safe iff not approval-gated.
        let tool = BashTool;
        let args = serde_json::json!({ "command": "echo hi" });
        assert!(!tool.is_parallel_safe(&args));

        let read_tool = ReadFileTool;
        let read_args = serde_json::json!({ "path": "foo.txt" });
        assert!(read_tool.is_parallel_safe(&read_args));
    }

    #[test]
    fn test_read_only_registry_has_six_tools() {
        let registry = ToolRegistry::with_read_only_tools();
        let names = registry.available_tool_names();
        assert_eq!(
            names,
            vec![
                "grep",
                "list_files",
                "list_skills",
                "read_file",
                "update_plan",
                "use_skill"
            ]
        );
    }

    fn make_context(tmp: &std::path::Path) -> ToolContext {
        ToolContext::new(tmp)
    }

    #[test]
    fn test_resolve_write_staged_redirects_skill_write() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        // Create the skills directory
        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        let result = ctx
            .resolve_write_staged(".hypercode/skills/foo.md")
            .unwrap();

        assert!(result.staged_notice.is_some());
        assert!(result.staged_notice.as_ref().unwrap().contains("/skills"));
        assert!(result
            .write_path
            .ends_with(".hypercode/pending/skills/foo.md"));
        assert!(result.read_path.ends_with(".hypercode/skills/foo.md"));
    }

    #[test]
    fn test_resolve_write_staged_in_place_edit() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        // Create both skills and pending directories with the pending file
        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();
        std::fs::create_dir_all(tmp.path().join(".hypercode/pending/skills")).unwrap();
        std::fs::write(
            tmp.path().join(".hypercode/pending/skills/foo.md"),
            "draft content",
        )
        .unwrap();

        let result = ctx
            .resolve_write_staged(".hypercode/skills/foo.md")
            .unwrap();

        // When pending file exists, read from it
        assert!(result
            .read_path
            .ends_with(".hypercode/pending/skills/foo.md"));
        assert!(result
            .write_path
            .ends_with(".hypercode/pending/skills/foo.md"));
    }

    #[test]
    fn test_resolve_write_staged_direct_pending_target() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        let result = ctx
            .resolve_write_staged(".hypercode/pending/skills/foo.md")
            .unwrap();

        assert!(result.staged_notice.is_some());
        assert!(result
            .write_path
            .ends_with(".hypercode/pending/skills/foo.md"));
    }

    #[test]
    fn test_resolve_write_staged_nested_denied() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        let result = ctx.resolve_write_staged(".hypercode/skills/sub/foo.md");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("protected metadata"));
    }

    #[test]
    fn test_resolve_write_staged_non_md_denied() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        let result = ctx.resolve_write_staged(".hypercode/skills/foo.txt");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("protected metadata"));
    }

    #[test]
    fn test_resolve_write_staged_other_hypercode_denied() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        std::fs::create_dir_all(tmp.path().join(".hypercode")).unwrap();

        let result = ctx.resolve_write_staged(".hypercode/hooks.json");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("protected metadata"));
    }

    #[test]
    fn test_resolve_write_staged_reserved_stems_denied() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        for stem in ["diff", "approve", "reject"] {
            let result = ctx.resolve_write_staged(&format!(".hypercode/skills/{}.md", stem));
            assert!(result.is_err(), "stem '{}' should be reserved", stem);
            assert!(
                result.unwrap_err().contains("reserved"),
                "stem '{}' error should mention reserved",
                stem
            );
        }
    }

    #[test]
    fn test_resolve_write_staged_normal_file_passthrough() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        let result = ctx.resolve_write_staged("src/main.rs").unwrap();
        assert!(result.staged_notice.is_none());
        assert!(result.write_path.ends_with("src/main.rs"));
        assert!(result.read_path.ends_with("src/main.rs"));
    }

    #[test]
    fn test_resolve_write_staged_with_allow_protected_writes() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path()).with_allow_protected_writes(true);

        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        // Even with allow_protected_writes, skill writes should still stage
        let result = ctx
            .resolve_write_staged(".hypercode/skills/foo.md")
            .unwrap();
        assert!(result.staged_notice.is_some());
        assert!(result
            .write_path
            .ends_with(".hypercode/pending/skills/foo.md"));
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_write_staged_symlink_escape_denied() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        // Create a symlink from .hypercode/skills to /tmp (outside workspace)
        std::fs::create_dir_all(tmp.path().join(".hypercode")).unwrap();
        symlink("/tmp", tmp.path().join(".hypercode/skills")).unwrap();

        let result = ctx.resolve_write_staged(".hypercode/skills/foo.md");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("outside workspace"));
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_write_staged_pending_symlink_escape_denied() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        // Create a REAL .hypercode/skills dir
        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        // Create .hypercode/pending as a real dir
        std::fs::create_dir_all(tmp.path().join(".hypercode/pending")).unwrap();

        // Create a temp dir OUTSIDE the workspace
        let outside = TempDir::new().unwrap();

        // Symlink .hypercode/pending/skills to the outside temp dir
        symlink(outside.path(), tmp.path().join(".hypercode/pending/skills")).unwrap();

        // resolve_write_staged must Err because the destination escapes the workspace
        let result = ctx.resolve_write_staged(".hypercode/skills/foo.md");
        assert!(
            result.is_err(),
            "symlinked pending dir should be detected as escape"
        );
        assert!(
            result.unwrap_err().contains("outside workspace"),
            "error should mention outside workspace"
        );
    }

    #[test]
    fn test_resolve_write_staged_no_symlink_pending_not_yet_exists() {
        let tmp = TempDir::new().unwrap();
        let ctx = make_context(tmp.path());

        // Create .hypercode/skills but NOT .hypercode/pending/skills
        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();

        // resolve_write_staged should succeed (guard passes when pending_path doesn't exist)
        let result = ctx.resolve_write_staged(".hypercode/skills/foo.md");
        assert!(
            result.is_ok(),
            "staging should proceed when pending dir doesn't exist yet"
        );
        let resolved = result.unwrap();
        assert!(resolved.staged_notice.is_some());
        assert!(resolved
            .write_path
            .ends_with(".hypercode/pending/skills/foo.md"));
    }

    #[cfg(unix)]
    #[test]
    fn test_resolve_write_staged_pending_parent_symlink_escape_denied() {
        use std::os::unix::fs::symlink;

        // Sibling config: .hypercode/pending symlinked to an outside dir that
        // does NOT contain skills/ — the guard must walk the ancestors and
        // catch it (create_dir_all would otherwise write through the symlink).
        let tmp = tempfile::TempDir::new().unwrap();
        let ctx = make_context(tmp.path());
        let outside = tempfile::TempDir::new().unwrap();

        std::fs::create_dir_all(tmp.path().join(".hypercode/skills")).unwrap();
        symlink(outside.path(), tmp.path().join(".hypercode/pending")).unwrap();

        let result = ctx.resolve_write_staged(".hypercode/skills/foo.md");
        assert!(
            result.is_err(),
            "symlinked .hypercode/pending (without skills/) must be caught by the ancestor walk"
        );
        assert!(result.unwrap_err().contains("outside workspace"));
    }

    #[test]
    fn test_is_reserved_skill_stem() {
        assert!(is_reserved_skill_stem("diff"));
        assert!(is_reserved_skill_stem("approve"));
        assert!(is_reserved_skill_stem("reject"));
        assert!(!is_reserved_skill_stem("foo"));
        assert!(!is_reserved_skill_stem("my-skill"));
    }
}
