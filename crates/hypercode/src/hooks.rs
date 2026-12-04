use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    #[serde(alias = "pre_tool_use")]
    PreToolUse,
    #[serde(alias = "post_tool_use")]
    PostToolUse,
    #[serde(alias = "session_start")]
    SessionStart,
    #[serde(alias = "stop")]
    Stop,
}

impl HookEvent {
    pub fn as_str(&self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::SessionStart => "SessionStart",
            HookEvent::Stop => "Stop",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookMatcher {
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

impl HookMatcher {
    pub fn matches(&self, tool_name: Option<&str>, file_path: Option<&str>) -> bool {
        if let Some(ref p) = self.tool {
            if let Some(n) = tool_name {
                if !Self::matches_pattern(p, n) {
                    return false;
                }
            } else {
                return false;
            }
        }
        if let Some(ref p) = self.path {
            if let Some(f) = file_path {
                if !Self::matches_pattern(p, f) {
                    return false;
                }
            } else {
                return false;
            }
        }
        true
    }

    fn matches_pattern(pattern: &str, value: &str) -> bool {
        if let Some(rest) = pattern
            .strip_prefix("regex:")
            .or_else(|| pattern.strip_prefix("re:"))
        {
            Regex::new(rest)
                .map(|re| re.is_match(value))
                .unwrap_or(false)
        } else if let Some(rest) = pattern.strip_prefix("glob:") {
            Self::glob_match(rest, value)
        } else if pattern
            .chars()
            .any(|c| matches!(c, '^' | '$' | '(' | ')' | '[' | ']' | '|' | '+' | '\\'))
        {
            Regex::new(pattern)
                .map(|re| re.is_match(value))
                .unwrap_or(false)
        } else {
            Self::glob_match(pattern, value)
        }
    }

    fn glob_match(pattern: &str, value: &str) -> bool {
        let regex_str = Self::glob_to_regex(pattern);
        let re = match Regex::new(&regex_str) {
            Ok(r) => r,
            Err(_) => return false,
        };
        if re.is_match(value) {
            return true;
        }
        // If pattern has no slash but value does, also check basename
        if !pattern.contains('/') && value.contains('/') {
            if let Some(basename) = value.rsplit('/').next() {
                return re.is_match(basename);
            }
        }
        false
    }

    fn glob_to_regex(pattern: &str) -> String {
        let mut result = String::from("^");
        let chars: Vec<char> = pattern.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '*' => {
                    if i + 1 < chars.len() && chars[i + 1] == '*' {
                        // ** matches any path segment
                        if i + 2 < chars.len() && chars[i + 2] == '/' {
                            result.push_str("(?:.*/)?");
                            i += 3;
                        } else {
                            result.push_str(".*");
                            i += 2;
                        }
                    } else {
                        // * matches anything except /
                        result.push_str("[^/]*");
                        i += 1;
                    }
                }
                '?' => {
                    result.push_str("[^/]");
                    i += 1;
                }
                c if matches!(
                    c,
                    '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' | '\\'
                ) =>
                {
                    result.push('\\');
                    result.push(c);
                    i += 1;
                }
                c => {
                    result.push(c);
                    i += 1;
                }
            }
        }
        result.push('$');
        result
    }
}

fn default_hook_timeout_ms() -> u64 {
    10_000
}
fn default_hook_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDefinition {
    #[serde(default)]
    pub name: Option<String>,
    pub event: HookEvent,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub matcher: Option<HookMatcher>,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_hook_enabled")]
    pub enabled: bool,
}

impl HookDefinition {
    pub fn matches(&self, tool_name: Option<&str>, file_path: Option<&str>) -> bool {
        match &self.matcher {
            Some(m) => m.matches(tool_name, file_path),
            None => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookPayload {
    pub event: HookEvent,
    pub workspace: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_args: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Allow { feedback: Option<String> },
    Block { reason: String },
}

#[derive(Debug, Clone)]
pub struct HookRunner {
    workspace_root: PathBuf,
    hooks: Vec<HookDefinition>,
    session_id: String,
}

impl HookRunner {
    pub fn new(workspace_root: impl Into<PathBuf>, hooks: Vec<HookDefinition>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            hooks,
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = session_id.into();
        self
    }

    pub fn load_for_workspace(workspace_root: &Path) -> Self {
        let user_hooks = Self::user_hooks_path();
        Self::load_from_paths(workspace_root, user_hooks.as_deref())
    }

    fn user_hooks_path() -> Option<PathBuf> {
        if let Ok(home) = std::env::var("HOME") {
            return Some(PathBuf::from(home).join(".hypercode/hooks.json"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            return Some(PathBuf::from(profile).join(".hypercode/hooks.json"));
        }
        None
    }

    pub fn load_from_paths(workspace_root: &Path, user_hooks_path: Option<&Path>) -> Self {
        let mut hooks = Vec::new();
        if let Some(path) = user_hooks_path {
            if let Some(h) = Self::load_hooks_file(path) {
                hooks.extend(h);
            }
        }
        let workspace_hooks = workspace_root.join(".hypercode/hooks.json");
        if let Some(h) = Self::load_hooks_file(&workspace_hooks) {
            hooks.extend(h);
        }
        let hooks_dir = workspace_root.join(".hypercode/hooks");
        if hooks_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&hooks_dir) {
                let mut files: Vec<PathBuf> = entries
                    .filter_map(|e| e.ok())
                    .filter(|e| {
                        e.path()
                            .extension()
                            .map(|ext| ext == "toml")
                            .unwrap_or(false)
                    })
                    .map(|e| e.path())
                    .collect();
                files.sort();
                for file in files {
                    if let Some(h) = Self::load_hooks_file(&file) {
                        hooks.extend(h);
                    }
                }
            }
        }
        Self::new(workspace_root, hooks)
    }

    fn load_hooks_file(path: &Path) -> Option<Vec<HookDefinition>> {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => return None,
        };
        if path.extension().map(|e| e == "toml").unwrap_or(false) {
            match content.parse::<toml::Value>() {
                Ok(toml_val) => {
                    if let Some(arr) = toml_val.get("hooks").and_then(|v| v.as_array()) {
                        let mut hooks = Vec::new();
                        for item in arr {
                            if let Ok(hook) =
                                serde_json::from_value(serde_json::to_value(item).ok()?)
                            {
                                hooks.push(hook);
                            }
                        }
                        return Some(hooks);
                    }
                    if let Ok(hook) = serde_json::from_value(serde_json::to_value(&toml_val).ok()?)
                    {
                        return Some(vec![hook]);
                    }
                }
                Err(e) => warn!("Failed to parse TOML hooks file {}: {}", path.display(), e),
            }
        } else {
            match serde_json::from_str::<serde_json::Value>(&content) {
                Ok(json_val) => {
                    if let Some(arr) = json_val.get("hooks").and_then(|v| v.as_array()) {
                        let mut hooks = Vec::new();
                        for item in arr {
                            if let Ok(hook) = serde_json::from_value(item.clone()) {
                                hooks.push(hook);
                            }
                        }
                        return Some(hooks);
                    }
                    if let Some(arr) = json_val.as_array() {
                        let mut hooks = Vec::new();
                        for item in arr {
                            if let Ok(hook) = serde_json::from_value(item.clone()) {
                                hooks.push(hook);
                            }
                        }
                        return Some(hooks);
                    }
                    if let Ok(hook) = serde_json::from_value(json_val) {
                        return Some(vec![hook]);
                    }
                }
                Err(e) => warn!("Failed to parse JSON hooks file {}: {}", path.display(), e),
            }
        }
        None
    }

    pub fn hooks(&self) -> &[HookDefinition] {
        &self.hooks
    }
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub async fn run_event(&self, payload: &HookPayload) -> HookOutcome {
        let mut feedbacks = Vec::new();
        for hook in &self.hooks {
            if !hook.enabled {
                continue;
            }
            if hook.event != payload.event {
                continue;
            }
            if !hook.matches(payload.tool_name.as_deref(), payload.file_path.as_deref()) {
                continue;
            }
            let outcome = self.run_single_hook(hook, payload).await;
            match outcome {
                HookOutcome::Block { reason } => return HookOutcome::Block { reason },
                HookOutcome::Allow { feedback } => {
                    if let Some(f) = feedback {
                        feedbacks.push(f);
                    }
                }
            }
        }
        if feedbacks.is_empty() {
            HookOutcome::Allow { feedback: None }
        } else {
            HookOutcome::Allow {
                feedback: Some(feedbacks.join("\n")),
            }
        }
    }

    pub async fn run_session_start(&self, workspace: &str) -> HookOutcome {
        let payload = HookPayload {
            event: HookEvent::SessionStart,
            workspace: workspace.to_string(),
            session_id: self.session_id.clone(),
            tool_name: None,
            tool_args: None,
            file_path: None,
            tool_output: None,
            is_error: None,
        };
        self.run_event(&payload).await
    }

    pub async fn run_pre_tool_use(
        &self,
        workspace: &str,
        tool_name: &str,
        tool_args: serde_json::Value,
        file_path: Option<&str>,
    ) -> HookOutcome {
        let payload = HookPayload {
            event: HookEvent::PreToolUse,
            workspace: workspace.to_string(),
            session_id: self.session_id.clone(),
            tool_name: Some(tool_name.to_string()),
            tool_args: Some(tool_args),
            file_path: file_path.map(|s| s.to_string()),
            tool_output: None,
            is_error: None,
        };
        self.run_event(&payload).await
    }

    pub async fn run_post_tool_use(
        &self,
        workspace: &str,
        tool_name: &str,
        tool_args: serde_json::Value,
        file_path: Option<&str>,
        tool_output: &str,
        is_error: bool,
    ) -> HookOutcome {
        let payload = HookPayload {
            event: HookEvent::PostToolUse,
            workspace: workspace.to_string(),
            session_id: self.session_id.clone(),
            tool_name: Some(tool_name.to_string()),
            tool_args: Some(tool_args),
            file_path: file_path.map(|s| s.to_string()),
            tool_output: Some(tool_output.to_string()),
            is_error: Some(is_error),
        };
        self.run_event(&payload).await
    }

    pub async fn run_stop(&self, workspace: &str) -> HookOutcome {
        let payload = HookPayload {
            event: HookEvent::Stop,
            workspace: workspace.to_string(),
            session_id: self.session_id.clone(),
            tool_name: None,
            tool_args: None,
            file_path: None,
            tool_output: None,
            is_error: None,
        };
        self.run_event(&payload).await
    }

    pub(crate) fn apply_hook_env_policy(cmd: &mut tokio::process::Command, workspace: &Path) {
        let policy = crate::sandbox::SandboxPolicy::restricted_for_workspace(workspace);
        crate::sandbox::apply_env_policy(cmd, &policy);
        // Also strip AWS_* env vars (case-insensitive)
        let aws_vars: Vec<String> = std::env::vars()
            .filter(|(k, _)| k.to_uppercase().starts_with("AWS_"))
            .map(|(k, _)| k)
            .collect();
        for var in aws_vars {
            cmd.env_remove(&var);
        }
    }

    async fn run_single_hook(&self, hook: &HookDefinition, payload: &HookPayload) -> HookOutcome {
        let payload_json = match serde_json::to_string(payload) {
            Ok(j) => j,
            Err(e) => {
                warn!("Failed to serialize hook payload: {}", e);
                return HookOutcome::Allow { feedback: None };
            }
        };

        let mut cmd = if hook.args.is_empty() {
            #[cfg(windows)]
            {
                let mut c = tokio::process::Command::new("cmd");
                c.arg("/C").arg(&hook.command);
                c
            }
            #[cfg(not(windows))]
            {
                let mut c = tokio::process::Command::new("sh");
                c.arg("-c").arg(&hook.command);
                c
            }
        } else {
            let mut c = tokio::process::Command::new(&hook.command);
            c.args(&hook.args);
            c
        };

        cmd.current_dir(&self.workspace_root);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        Self::apply_hook_env_policy(&mut cmd, &self.workspace_root);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                warn!("Failed to spawn hook '{}': {}", hook.command, e);
                return HookOutcome::Allow { feedback: None };
            }
        };

        let pid = child.id();
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            if let Err(e) = stdin.write_all(payload_json.as_bytes()).await {
                warn!("Failed to write hook payload: {}", e);
            }
            drop(stdin);
        }

        let timeout = std::time::Duration::from_millis(hook.timeout_ms);
        let result = tokio::time::timeout(timeout, child.wait_with_output()).await;

        match result {
            Ok(Ok(output)) => {
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if output.status.success() {
                    let feedback = if stdout.is_empty() {
                        None
                    } else {
                        Some(stdout)
                    };
                    HookOutcome::Allow { feedback }
                } else if payload.event == HookEvent::PreToolUse && output.status.code() == Some(2)
                {
                    let reason = if !stderr.is_empty() {
                        stderr
                    } else if !stdout.is_empty() {
                        stdout
                    } else {
                        "Blocked by PreToolUse hook".to_string()
                    };
                    HookOutcome::Block { reason }
                } else {
                    warn!(
                        "Hook '{}' exited with non-zero status: {}",
                        hook.command, output.status
                    );
                    HookOutcome::Allow { feedback: None }
                }
            }
            Ok(Err(e)) => {
                warn!("Hook '{}' failed: {}", hook.command, e);
                HookOutcome::Allow { feedback: None }
            }
            Err(_) => {
                warn!(
                    "Hook '{}' timed out after {}ms",
                    hook.command, hook.timeout_ms
                );
                #[cfg(unix)]
                if let Some(pgid) = pid {
                    let _ = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(format!("kill -KILL -{} >/dev/null 2>&1 || true", pgid))
                        .status();
                }
                HookOutcome::Allow { feedback: None }
            }
        }
    }
}
