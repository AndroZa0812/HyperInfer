//! MCP server configuration, validation, and persistence.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn default_true() -> bool {
    true
}

/// Transport type for an MCP server connection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
    },
    StreamableHttp {
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
    },
    Sse {
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
    },
    Gateway {
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
    },
}

/// Configuration for a single MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransport,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub auto_load: bool,
}

/// Top-level MCP configuration file structure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpFileConfig {
    #[serde(default = "default_true")]
    pub catalog_mode: bool,
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
}

/// Connection status for an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum McpConnectionStatus {
    Connected,
    Disconnected,
    Error { message: String },
}

/// Safe read-only view of an MCP server config for CLI/API/UI.
/// Never exposes raw secret values.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpServerView {
    pub name: String,
    pub transport_type: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env_masked: HashMap<String, String>,
    pub headers_masked: HashMap<String, String>,
    pub enabled: bool,
    pub auto_load: bool,
    pub status: McpConnectionStatus,
    pub tool_count: usize,
}

/// Validate an MCP server name.
pub fn validate_server_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Server name cannot be empty".to_string());
    }
    if name.len() > 64 {
        return Err("Server name must be <= 64 characters".to_string());
    }
    if name.contains("__") {
        return Err("Server name must not contain '__'".to_string());
    }
    for ch in name.chars() {
        if !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_' {
            return Err(format!("Server name contains invalid character: '{}'", ch));
        }
    }
    Ok(())
}

/// Validate an MCP transport configuration.
pub fn validate_transport(transport: &McpTransport) -> Result<(), String> {
    match transport {
        McpTransport::Stdio { command, .. } => {
            if command.is_empty() {
                return Err("Stdio command cannot be empty".to_string());
            }
            if command.contains('\0') {
                return Err("Stdio command contains null character".to_string());
            }
            if command.contains('\n') || command.contains('\r') {
                return Err("Stdio command contains newline character".to_string());
            }
        }
        McpTransport::StreamableHttp { url, .. }
        | McpTransport::Sse { url, .. }
        | McpTransport::Gateway { url, .. } => {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err("URL must start with http:// or https://".to_string());
            }
            let after_scheme = url
                .strip_prefix("http://")
                .or_else(|| url.strip_prefix("https://"))
                .unwrap();
            let host = after_scheme.split('/').next().unwrap_or("");
            if host.is_empty() {
                return Err("URL must have a non-empty host".to_string());
            }
            for ch in url.chars() {
                if ch.is_whitespace() || ch < ' ' {
                    return Err("URL contains whitespace or control characters".to_string());
                }
            }
        }
    }
    Ok(())
}

/// Mask a secret value for display.
///
/// Values that are environment templates (`$VAR`, `${VAR}`, optionally embedded in
/// text such as `"Bearer $LINEAR_API_KEY"`) are not secrets themselves, so they are
/// shown as written; anything else is masked.
pub fn mask_secret_value(val: &str) -> String {
    if has_env_reference(val) {
        val.to_string()
    } else {
        "***".to_string()
    }
}

/// Resolve environment variable references anywhere in `val`.
///
/// Unlike the previous implementation — which only expanded a value that *started*
/// with `$` — this also handles references embedded in a larger string, so a header
/// like `"Bearer $LINEAR_API_KEY"` becomes `"Bearer <key>"` instead of being sent
/// literally (which always failed authentication). Missing variables expand to an
/// empty string, matching the previous single-reference behaviour.
pub fn resolve_env_value(val: &str) -> String {
    if !val.contains('$') {
        return val.to_string();
    }
    expand_refs(val)
}

fn expand_refs(val: &str) -> String {
    let mut out = String::with_capacity(val.len());
    let mut rest = val;
    while !rest.is_empty() {
        let Some(dollar) = rest.find('$') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..dollar]);
        let tail = &rest[dollar..];
        let Some((name, len)) = parse_env_ref(tail) else {
            // Not a reference (e.g. a literal price or escaped dollar): keep it.
            out.push('$');
            rest = &tail[1..];
            continue;
        };
        if let Ok(value) = env::var(&name) {
            // Insert the value verbatim: a `$WORD` inside it is literal data, not
            // another reference, so secrets are never re-interpreted.
            out.push_str(&value);
        }
        rest = &tail[len..];
    }
    out
}

/// Parse a reference that starts with `$`. Returns the variable name and the total
/// number of bytes consumed (including the `$`), or `None` when it is not a reference.
fn parse_env_ref(tail: &str) -> Option<(String, usize)> {
    let after = tail.strip_prefix('$')?;
    let (name, len) = if let Some(inner) = after.strip_prefix('{') {
        let end = inner.find('}')?;
        let name = &inner[..end];
        if !is_valid_env_name(name) {
            return None;
        }
        (name.to_string(), end + 3)
    } else {
        let end = after
            .char_indices()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_'))
            .map(|(i, _)| i)
            .unwrap_or(after.len());
        if end == 0 || !is_valid_env_name(&after[..end]) {
            return None;
        }
        (after[..end].to_string(), end + 1)
    };
    Some((name, len))
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn has_env_reference(val: &str) -> bool {
    let mut rest = val;
    while let Some(dollar) = rest.find('$') {
        if parse_env_ref(&rest[dollar..]).is_some() {
            return true;
        }
        rest = &rest[dollar + 1..];
    }
    false
}

/// Mask all values in a map for display.
pub fn mask_map(map: &HashMap<String, String>) -> HashMap<String, String> {
    map.iter()
        .map(|(k, v)| (k.clone(), mask_secret_value(v)))
        .collect()
}

impl McpServerConfig {
    /// Convert to a safe read-only view for display.
    pub fn to_view(&self, status: McpConnectionStatus, tool_count: usize) -> McpServerView {
        let (transport_type, command, args, url, env_masked, headers_masked) = match &self.transport
        {
            McpTransport::Stdio { command, args, env } => (
                "stdio".to_string(),
                Some(command.clone()),
                args.clone(),
                None,
                mask_map(env),
                HashMap::new(),
            ),
            McpTransport::StreamableHttp { url, headers } => (
                "streamable_http".to_string(),
                None,
                Vec::new(),
                Some(url.clone()),
                HashMap::new(),
                mask_map(headers),
            ),
            McpTransport::Sse { url, headers } => (
                "sse".to_string(),
                None,
                Vec::new(),
                Some(url.clone()),
                HashMap::new(),
                mask_map(headers),
            ),
            McpTransport::Gateway { url, headers } => (
                "gateway".to_string(),
                None,
                Vec::new(),
                Some(url.clone()),
                HashMap::new(),
                mask_map(headers),
            ),
        };

        McpServerView {
            name: self.name.clone(),
            transport_type,
            command,
            args,
            url,
            env_masked,
            headers_masked,
            enabled: self.enabled,
            auto_load: self.auto_load,
            status,
            tool_count,
        }
    }
}

impl McpFileConfig {
    /// Path to workspace MCP config file.
    pub fn workspace_config_path(workspace_root: &Path) -> PathBuf {
        workspace_root.join(".hypercode").join("mcp.json")
    }

    /// Load MCP config for a workspace, merging user and workspace configs.
    pub fn load_for_workspace(workspace_root: &Path) -> Self {
        let mut config = Self::default();

        // Load user config from ~/.hypercode/mcp.json if present
        if let Ok(home) = env::var("HOME") {
            let user_config_path = PathBuf::from(home).join(".hypercode").join("mcp.json");
            if user_config_path.exists() {
                if let Ok(content) = fs::read_to_string(&user_config_path) {
                    if let Ok(user_config) = serde_json::from_str::<McpFileConfig>(&content) {
                        config = user_config;
                    }
                }
            }
        }

        // Load workspace config and merge on top
        let workspace_config_path = Self::workspace_config_path(workspace_root);
        if workspace_config_path.exists() {
            if let Ok(content) = fs::read_to_string(&workspace_config_path) {
                if let Ok(workspace_config) = serde_json::from_str::<McpFileConfig>(&content) {
                    config.catalog_mode = workspace_config.catalog_mode;
                    // Merge servers: workspace overrides same name
                    let mut servers = config.servers;
                    for ws_server in workspace_config.servers {
                        if let Some(pos) = servers.iter().position(|s| s.name == ws_server.name) {
                            servers[pos] = ws_server;
                        } else {
                            servers.push(ws_server);
                        }
                    }
                    config.servers = servers;
                }
            }
        }

        config
    }

    /// Save MCP config to workspace.
    pub fn save_to_workspace(&self, workspace_root: &Path) -> Result<(), String> {
        let config_dir = workspace_root.join(".hypercode");
        let config_path = Self::workspace_config_path(workspace_root);

        // Create .hypercode directory with 0o700 permissions
        if !config_dir.exists() {
            fs::create_dir_all(&config_dir)
                .map_err(|e| format!("Failed to create config directory: {}", e))?;
            #[cfg(unix)]
            {
                fs::set_permissions(&config_dir, fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("Failed to set config directory permissions: {}", e))?;
            }
        }

        // Write pretty JSON with 0o600 permissions on Unix so secrets are never
        // briefly world-readable on creation.
        let content = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {}", e))?;
        #[cfg(unix)]
        {
            use std::fs::OpenOptions;
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&config_path)
                .map_err(|e| format!("Failed to open config file: {}", e))?;
            // Tighten permissions on existing files before writing secrets
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("Failed to set file permissions: {}", e))?;
            file.write_all(content.as_bytes())
                .map_err(|e| format!("Failed to write config file: {}", e))?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&config_path, content)
                .map_err(|e| format!("Failed to write config file: {}", e))?;
        }

        Ok(())
    }
}

impl Default for McpFileConfig {
    fn default() -> Self {
        Self {
            catalog_mode: true,
            servers: Vec::new(),
        }
    }
}

#[cfg(test)]
static TEST_HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Points `$HOME` at a temp directory for the duration of a test, so MCP
/// tests never read the developer's real `~/.hypercode/mcp.json`.
///
/// The loader reads `$HOME` directly (not `HYPERCODE_CONFIG_DIR`), and tests
/// run in parallel threads, so the lock serialises any test that mutates it.
#[cfg(test)]
pub(crate) struct TestHomeGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    old_home: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl TestHomeGuard {
    pub(crate) fn new(tmp: &tempfile::TempDir) -> Self {
        let _lock = TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old_home = std::env::var_os("HOME");
        std::env::set_var("HOME", tmp.path());
        Self { _lock, old_home }
    }
}

#[cfg(test)]
impl Drop for TestHomeGuard {
    fn drop(&mut self) {
        match &self.old_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_save_load_roundtrip() {
        let tmp = TempDir::new().unwrap();
        // Isolate from the developer's global ~/.hypercode/mcp.json.
        let _home = TestHomeGuard::new(&tmp);
        let config = McpFileConfig {
            catalog_mode: true,
            servers: vec![McpServerConfig {
                name: "test-server".to_string(),
                transport: McpTransport::Stdio {
                    command: "echo".to_string(),
                    args: vec!["hello".to_string()],
                    env: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            }],
        };

        config.save_to_workspace(tmp.path()).unwrap();
        let loaded = McpFileConfig::load_for_workspace(tmp.path());
        assert_eq!(config, loaded);
    }

    #[test]
    #[cfg(unix)]
    fn test_file_permissions() {
        let tmp = TempDir::new().unwrap();
        let config = McpFileConfig::default();
        config.save_to_workspace(tmp.path()).unwrap();

        let config_path = McpFileConfig::workspace_config_path(tmp.path());
        let metadata = fs::metadata(&config_path).unwrap();
        let mode = metadata.permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let config_dir = tmp.path().join(".hypercode");
        let dir_metadata = fs::metadata(&config_dir).unwrap();
        let dir_mode = dir_metadata.permissions().mode();
        assert_eq!(dir_mode & 0o777, 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn test_existing_file_permissions_tightened() {
        let tmp = TempDir::new().unwrap();
        let config_path = McpFileConfig::workspace_config_path(tmp.path());
        let config_dir = tmp.path().join(".hypercode");

        // Create directory and file with broad permissions
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(&config_path, "{}").unwrap();
        fs::set_permissions(&config_path, fs::Permissions::from_mode(0o644)).unwrap();

        // Verify initial permissions
        let metadata = fs::metadata(&config_path).unwrap();
        let mode = metadata.permissions().mode();
        assert_eq!(mode & 0o777, 0o644);

        // Save config - should tighten to 0o600
        let config = McpFileConfig::default();
        config.save_to_workspace(tmp.path()).unwrap();

        // Verify tightened permissions
        let metadata = fs::metadata(&config_path).unwrap();
        let mode = metadata.permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn test_secret_masking() {
        let config = McpServerConfig {
            name: "secret-server".to_string(),
            transport: McpTransport::StreamableHttp {
                url: "https://api.example.com".to_string(),
                headers: HashMap::from([
                    (
                        "Authorization".to_string(),
                        "Bearer my-secret-token".to_string(),
                    ),
                    ("X-API-Key".to_string(), "$API_KEY".to_string()),
                ]),
            },
            enabled: true,
            auto_load: false,
        };

        let view = config.to_view(McpConnectionStatus::Connected, 5);
        assert_eq!(view.headers_masked["Authorization"], "***");
        assert_eq!(view.headers_masked["X-API-Key"], "$API_KEY");
        assert_eq!(view.tool_count, 5);
    }

    #[test]
    fn test_env_resolution() {
        env::set_var("TEST_MCP_VAR", "resolved-value");
        assert_eq!(resolve_env_value("$TEST_MCP_VAR"), "resolved-value");
        assert_eq!(resolve_env_value("literal"), "literal");
        assert_eq!(resolve_env_value("$NONEXISTENT_VAR"), "");
        env::remove_var("TEST_MCP_VAR");
    }

    #[test]
    fn test_env_resolution_inline_references() {
        env::set_var("TEST_MCP_API_KEY", "test-token");
        // The exact case from the Linear MCP docs: a static prefix before the reference.
        assert_eq!(
            resolve_env_value("Bearer $TEST_MCP_API_KEY"),
            "Bearer test-token"
        );
        assert_eq!(resolve_env_value("${TEST_MCP_API_KEY}"), "test-token");
        assert_eq!(
            resolve_env_value("prefix-$TEST_MCP_API_KEY-suffix"),
            "prefix-test-token-suffix"
        );
        assert_eq!(
            resolve_env_value("$TEST_MCP_API_KEY-$TEST_MCP_API_KEY"),
            "test-token-test-token"
        );
        assert_eq!(resolve_env_value("$NONEXISTENT_VAR_XYZ"), "");
        assert_eq!(resolve_env_value("literal"), "literal");
        // "$5" is not a variable name, so it must be left alone.
        assert_eq!(resolve_env_value("cost $5"), "cost $5");
        // A resolved value is inserted verbatim: `$WORD` inside it is literal data.
        env::set_var("TEST_MCP_NESTED", "prefix-$TEST_MCP_API_KEY");
        assert_eq!(
            resolve_env_value("$TEST_MCP_NESTED"),
            "prefix-$TEST_MCP_API_KEY"
        );
        env::remove_var("TEST_MCP_NESTED");
        env::remove_var("TEST_MCP_API_KEY");
    }

    #[test]
    fn test_mask_secret_value_inline_reference() {
        env::set_var("TEST_MCP_MASK_KEY", "s3cr3t");
        assert_eq!(
            mask_secret_value("Bearer $TEST_MCP_MASK_KEY"),
            "Bearer $TEST_MCP_MASK_KEY"
        );
        assert_eq!(
            mask_secret_value("$TEST_MCP_MASK_KEY"),
            "$TEST_MCP_MASK_KEY"
        );
        assert_eq!(mask_secret_value("Bearer s3cr3t"), "***");
        env::remove_var("TEST_MCP_MASK_KEY");
    }

    #[test]
    fn test_server_name_validation() {
        assert!(validate_server_name("valid-name").is_ok());
        assert!(validate_server_name("valid_name").is_ok());
        assert!(validate_server_name("name123").is_ok());
        assert!(validate_server_name("").is_err());
        assert!(validate_server_name(&"a".repeat(65)).is_err());
        assert!(validate_server_name("name__double").is_err());
        assert!(validate_server_name("name with space").is_err());
        assert!(validate_server_name("name/slash").is_err());
    }

    #[test]
    fn test_transport_validation() {
        let stdio = McpTransport::Stdio {
            command: "echo".to_string(),
            args: vec![],
            env: HashMap::new(),
        };
        assert!(validate_transport(&stdio).is_ok());

        let empty_cmd = McpTransport::Stdio {
            command: "".to_string(),
            args: vec![],
            env: HashMap::new(),
        };
        assert!(validate_transport(&empty_cmd).is_err());

        let http = McpTransport::StreamableHttp {
            url: "https://api.example.com/mcp".to_string(),
            headers: HashMap::new(),
        };
        assert!(validate_transport(&http).is_ok());

        let bad_url = McpTransport::StreamableHttp {
            url: "ftp://example.com".to_string(),
            headers: HashMap::new(),
        };
        assert!(validate_transport(&bad_url).is_err());

        let no_host = McpTransport::StreamableHttp {
            url: "https://".to_string(),
            headers: HashMap::new(),
        };
        assert!(validate_transport(&no_host).is_err());
    }
}
