//! MCP client manager for loading, connecting, and calling tools.

use crate::mcp::client_ops::{call_tool, disconnect_server, fetch_server_tools, ServerRuntime};
use crate::mcp::config::{McpConnectionStatus, McpFileConfig, McpServerConfig, McpServerView};
use crate::mcp::config_ops::{add_server, remove_server, set_catalog_mode, set_enabled};
use crate::mcp::tools::McpToolInfo;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// Manages MCP server connections and tool calls for a workspace.
pub struct McpManager {
    workspace_root: PathBuf,
    config: Arc<RwLock<McpFileConfig>>,
    /// Session-scoped in-memory servers (e.g. ACP client-supplied) kept separate
    /// from `config` so `add_server`/`remove_server`/`save_config` never persist
    /// ephemeral headers or env vars to disk or overwrite persistent servers.
    ephemeral_servers: Arc<RwLock<HashMap<String, McpServerConfig>>>,
    runtime: Arc<RwLock<HashMap<String, ServerRuntime>>>,
    loaded_skills: Arc<RwLock<HashSet<String>>>,
    http: reqwest::Client,
    /// Restricted HTTP client for session-scoped ephemeral (client-supplied)
    /// MCP servers: disables redirects and enforces `SafeResolver` to block
    /// DNS rebinding / SSRF against loopback, private, and link-local IPs.
    ephemeral_http: reqwest::Client,
    timeout: Duration,
    /// Set to true whenever a server connects, disconnects, or is reloaded.
    /// The agent checks this before each turn and syncs tools if dirty.
    mcp_tools_dirty: Arc<AtomicBool>,
    /// Incremented whenever the server configuration changes (reload/remove/disable)
    /// so in-flight background handshakes cannot restore superseded servers.
    config_generation: Arc<AtomicU64>,
}

impl McpManager {
    fn build_ephemeral_http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(hyperinfer_client::safe_resolver::SafeResolver))
            .build()
            .expect("failed to build restricted HTTP client for ephemeral MCP servers")
    }

    /// Create an empty MCP manager with no servers configured.
    /// Used for subagents that don't need MCP tools.
    pub fn empty() -> Self {
        Self {
            workspace_root: PathBuf::from("."),
            config: Arc::new(RwLock::new(McpFileConfig {
                servers: Vec::new(),
                catalog_mode: false,
            })),
            ephemeral_servers: Arc::new(RwLock::new(HashMap::new())),
            runtime: Arc::new(RwLock::new(HashMap::new())),
            loaded_skills: Arc::new(RwLock::new(HashSet::new())),
            http: reqwest::Client::new(),
            ephemeral_http: Self::build_ephemeral_http_client(),
            timeout: Duration::from_secs(30),
            mcp_tools_dirty: Arc::new(AtomicBool::new(false)),
            config_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Load MCP configuration for a workspace.
    pub fn load_for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        let root = workspace_root.into();
        let config = McpFileConfig::load_for_workspace(&root);
        Self::with_config(root, config)
    }

    /// Build a manager from an in-memory configuration without touching disk.
    pub fn with_config(workspace_root: impl Into<PathBuf>, config: McpFileConfig) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            config: Arc::new(RwLock::new(config)),
            ephemeral_servers: Arc::new(RwLock::new(HashMap::new())),
            runtime: Arc::new(RwLock::new(HashMap::new())),
            loaded_skills: Arc::new(RwLock::new(HashSet::new())),
            http: reqwest::Client::new(),
            ephemeral_http: Self::build_ephemeral_http_client(),
            timeout: Duration::from_secs(30),
            mcp_tools_dirty: Arc::new(AtomicBool::new(false)),
            config_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Set the timeout for MCP operations.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Mark the tool registry as needing a sync (called after connect/disconnect/reload).
    fn mark_dirty(&self) {
        self.mcp_tools_dirty.store(true, Ordering::SeqCst);
    }

    /// Check if the tool registry needs syncing.
    pub fn is_dirty(&self) -> bool {
        self.mcp_tools_dirty.load(Ordering::SeqCst)
    }

    /// Clear the dirty flag after syncing.
    pub fn clear_dirty(&self) {
        self.mcp_tools_dirty.store(false, Ordering::SeqCst);
    }

    /// Atomically take and clear the dirty flag so concurrent updates during sync
    /// are not lost.
    pub fn take_dirty(&self) -> bool {
        self.mcp_tools_dirty.swap(false, Ordering::SeqCst)
    }

    /// Check if catalog mode is enabled.
    pub async fn is_catalog_mode(&self) -> bool {
        self.config.read().await.catalog_mode
    }

    /// Enable or disable catalog mode.
    pub async fn set_catalog_mode(&self, enabled: bool) -> Result<(), String> {
        set_catalog_mode(&self.config, &self.workspace_root, enabled).await
    }

    /// Resolve a server configuration by name, checking the ephemeral overlay
    /// first and falling back to persistent config. Returns `(config, is_ephemeral)`.
    async fn resolve_server_with_source(&self, name: &str) -> Option<(McpServerConfig, bool)> {
        if let Some(ephemeral) = self.ephemeral_servers.read().await.get(name) {
            return Some((ephemeral.clone(), true));
        }
        self.config
            .read()
            .await
            .servers
            .iter()
            .find(|s| s.name == name)
            .cloned()
            .map(|cfg| (cfg, false))
    }

    /// List all configured MCP servers (persistent + ephemeral overlay).
    pub async fn list_servers(&self) -> Vec<McpServerView> {
        let config = self.config.read().await;
        let ephemeral = self.ephemeral_servers.read().await;
        let runtime = self.runtime.read().await;
        let mut by_name: HashMap<String, &McpServerConfig> = HashMap::new();
        for server in &config.servers {
            by_name.insert(server.name.clone(), server);
        }
        for (name, server) in ephemeral.iter() {
            by_name.insert(name.clone(), server);
        }
        let mut views = Vec::with_capacity(by_name.len());
        for server in by_name.into_values() {
            let rt = runtime.get(&server.name);
            let status = rt
                .map(|r| r.status.clone())
                .unwrap_or(McpConnectionStatus::Disconnected);
            let tool_count = rt.map(|r| r.tools.len()).unwrap_or(0);
            views.push(server.to_view(status, tool_count));
        }
        views.sort_by(|a, b| a.name.cmp(&b.name));
        views
    }

    /// List all tools from connected servers, optionally filtered by server.
    pub async fn list_tools(&self, server_filter: Option<&str>) -> Vec<McpToolInfo> {
        let runtime = self.runtime.read().await;
        let mut tools = Vec::new();
        for (name, rt) in runtime.iter() {
            if let Some(filter) = server_filter {
                if name != filter {
                    continue;
                }
            }
            tools.extend(rt.tools.clone());
        }
        tools.sort_by(|a, b| a.namespaced_name.cmp(&b.namespaced_name));
        tools
    }

    /// Get the list of loaded skill names.
    pub async fn loaded_skills(&self) -> Vec<String> {
        let skills = self.loaded_skills.read().await;
        let mut names: Vec<String> = skills.iter().cloned().collect();
        names.sort();
        names
    }

    /// Record that a skill has been loaded.
    pub async fn record_loaded_skill(&self, name: String) {
        self.loaded_skills.write().await.insert(name);
    }

    /// Add a new MCP server configuration.
    pub async fn add_server(&self, cfg: McpServerConfig) -> Result<(), String> {
        add_server(&self.config, &self.workspace_root, cfg).await
    }

    /// Register or replace an MCP server in memory without persisting to disk.
    /// Used for session-scoped servers supplied by ACP clients.
    pub async fn register_ephemeral_server(&self, cfg: McpServerConfig) -> Result<(), String> {
        crate::mcp::config::validate_server_name(&cfg.name)?;
        crate::mcp::config::validate_transport(&cfg.transport)?;
        let name = cfg.name.clone();
        self.ephemeral_servers
            .write()
            .await
            .insert(name.clone(), cfg);
        self.config_generation.fetch_add(1, Ordering::SeqCst);
        self.runtime.write().await.remove(&name);
        self.mark_dirty();
        Ok(())
    }

    /// Remove an MCP server by name.
    ///
    /// If an ephemeral overlay entry exists for `name`, only that overlay is
    /// removed so any shadowed persistent server on disk remains intact.
    pub async fn remove_server(&self, name: &str) -> Result<bool, String> {
        let removed = if self.ephemeral_servers.write().await.remove(name).is_some() {
            true
        } else {
            remove_server(&self.config, &self.workspace_root, name).await?
        };
        if removed {
            self.config_generation.fetch_add(1, Ordering::SeqCst);
            self.runtime.write().await.remove(name);
            self.mark_dirty();
        }
        Ok(removed)
    }

    /// Enable or disable an MCP server.
    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), String> {
        let updated_ephemeral = {
            let mut ephemeral = self.ephemeral_servers.write().await;
            if let Some(server) = ephemeral.get_mut(name) {
                server.enabled = enabled;
                true
            } else {
                false
            }
        };
        if !updated_ephemeral {
            set_enabled(&self.config, &self.workspace_root, name, enabled).await?;
        }
        if !enabled {
            self.config_generation.fetch_add(1, Ordering::SeqCst);
            // Clear runtime state so disabled servers don't appear connected
            let mut rt = self.runtime.write().await;
            if let Some(entry) = rt.get_mut(name) {
                entry.status = McpConnectionStatus::Disconnected;
                entry.tools.clear();
            }
            self.mark_dirty();
        }
        Ok(())
    }

    /// Connect to an MCP server and load its tools.
    pub async fn connect_server(&self, name: &str) -> Result<Vec<McpToolInfo>, String> {
        let (server, is_ephemeral, generation) = {
            let (server, is_ephemeral) = self
                .resolve_server_with_source(name)
                .await
                .ok_or(format!("Server '{}' not found", name))?;
            (
                server,
                is_ephemeral,
                self.config_generation.load(Ordering::SeqCst),
            )
        };
        let http = if is_ephemeral {
            &self.ephemeral_http
        } else {
            &self.http
        };
        let result = fetch_server_tools(name, &server, http, self.timeout).await;

        // Atomically verify the effective server config has not been removed,
        // disabled, or replaced before publishing connection state to `runtime`.
        // Lock order matches `list_servers`: `config` -> `ephemeral_servers` -> `runtime`.
        {
            let config = self.config.read().await;
            let ephemeral = self.ephemeral_servers.read().await;
            let mut runtime = self.runtime.write().await;

            if self.config_generation.load(Ordering::SeqCst) != generation {
                let current = if let Some(ep) = ephemeral.get(name) {
                    Some((ep, true))
                } else {
                    config
                        .servers
                        .iter()
                        .find(|s| s.name == name)
                        .map(|s| (s, false))
                };
                let matches = current.is_some_and(|(cur, cur_ep)| {
                    cur.enabled && cur_ep == is_ephemeral && cur == &server
                });
                if !matches {
                    return Err(format!(
                        "Server '{}' configuration changed while connecting",
                        name
                    ));
                }
            }

            match &result {
                Ok(tools) => {
                    runtime.insert(
                        name.to_string(),
                        ServerRuntime {
                            status: McpConnectionStatus::Connected,
                            tools: tools.clone(),
                        },
                    );
                }
                Err(e) => {
                    runtime.insert(
                        name.to_string(),
                        ServerRuntime {
                            status: McpConnectionStatus::Error { message: e.clone() },
                            tools: Vec::new(),
                        },
                    );
                }
            }
        }
        self.mark_dirty();
        result
    }

    /// Alias for connect_server.
    pub async fn load_server(&self, name: &str) -> Result<Vec<McpToolInfo>, String> {
        self.connect_server(name).await
    }

    /// Names of servers that are enabled and marked `auto_load` in config or
    /// the ephemeral overlay.
    pub async fn auto_load_server_names(&self) -> Vec<String> {
        let config = self.config.read().await;
        let ephemeral = self.ephemeral_servers.read().await;
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        for s in &config.servers {
            if let Some(ep) = ephemeral.get(&s.name) {
                if ep.enabled && ep.auto_load && seen.insert(ep.name.clone()) {
                    names.push(ep.name.clone());
                }
            } else if s.enabled && s.auto_load && seen.insert(s.name.clone()) {
                names.push(s.name.clone());
            }
        }
        for ep in ephemeral.values() {
            if ep.enabled && ep.auto_load && seen.insert(ep.name.clone()) {
                names.push(ep.name.clone());
            }
        }
        names
    }

    /// Connect every enabled `auto_load` server concurrently.
    ///
    /// Returns one entry per server in config order, with the tool count or the
    /// connection error, so one slow or broken server never delays the others.
    pub async fn connect_auto_load(&self) -> Vec<(String, Result<usize, String>)> {
        let names = self.auto_load_server_names().await;
        futures::future::join_all(names.into_iter().map(|name| async move {
            let result = self.connect_server(&name).await;
            (name, result.map(|tools| tools.len()))
        }))
        .await
    }

    /// Disconnect from an MCP server.
    pub async fn disconnect_server(&self, name: &str) -> Result<(), String> {
        let result = disconnect_server(name, &self.runtime).await;
        self.mark_dirty();
        result
    }

    /// Alias for disconnect_server.
    pub async fn unload_server(&self, name: &str) -> Result<(), String> {
        self.disconnect_server(name).await
    }

    /// Reload an MCP server's tools.
    pub async fn reload_server(&self, name: &str) -> Result<Vec<McpToolInfo>, String> {
        self.disconnect_server(name).await?;
        self.connect_server(name).await
    }

    /// Reload all connected servers.
    pub async fn reload_all(&self) -> Vec<(String, Result<usize, String>)> {
        let servers = self.list_servers().await;
        let mut results = Vec::new();
        for server in servers {
            match self.reload_server(&server.name).await {
                Ok(tools) => results.push((server.name, Ok(tools.len()))),
                Err(e) => results.push((server.name, Err(e))),
            }
        }
        results
    }

    /// Reload the MCP configuration from disk.
    /// Returns the number of servers in the reloaded config.
    pub async fn reload_from_disk(&self) -> usize {
        let new_config = McpFileConfig::load_for_workspace(&self.workspace_root);
        let mut enabled_names: HashSet<String> = new_config
            .servers
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.name.clone())
            .collect();
        for (name, ep) in self.ephemeral_servers.read().await.iter() {
            if ep.enabled {
                enabled_names.insert(name.clone());
            } else {
                enabled_names.remove(name);
            }
        }
        let count = new_config.servers.len();
        {
            let mut config = self.config.write().await;
            *config = new_config;
        }
        self.config_generation.fetch_add(1, Ordering::SeqCst);
        self.runtime
            .write()
            .await
            .retain(|name, _| enabled_names.contains(name));
        self.mark_dirty();
        count
    }

    /// Call a tool by its namespaced name.
    pub async fn call_tool(
        &self,
        namespaced_name: &str,
        arguments: serde_json::Value,
    ) -> Result<String, String> {
        let parts: Vec<&str> = namespaced_name.split("__").collect();
        if parts.len() != 2 {
            return Err(format!(
                "Invalid namespaced tool name '{}', expected 'server__tool'",
                namespaced_name
            ));
        }
        let server_name = parts[0];

        let (server, is_ephemeral) = self
            .resolve_server_with_source(server_name)
            .await
            .ok_or(format!("Server '{}' not found", server_name))?;
        let http = if is_ephemeral {
            &self.ephemeral_http
        } else {
            &self.http
        };

        call_tool(namespaced_name, arguments, &server, http, self.timeout).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpTransport;

    #[tokio::test]
    async fn test_ephemeral_server_never_persisted_on_add_server() {
        let ws = tempfile::TempDir::new().unwrap();
        let manager = McpManager::with_config(
            ws.path(),
            McpFileConfig {
                servers: Vec::new(),
                catalog_mode: false,
            },
        );

        let mut secret_headers = HashMap::new();
        secret_headers.insert(
            "Authorization".to_string(),
            "Bearer super-secret".to_string(),
        );
        manager
            .register_ephemeral_server(McpServerConfig {
                name: "ephemeral-http".to_string(),
                transport: McpTransport::StreamableHttp {
                    url: "http://127.0.0.1:9999/mcp".to_string(),
                    headers: secret_headers,
                },
                enabled: true,
                auto_load: true,
            })
            .await
            .unwrap();

        // Adding a persistent server triggers save_to_workspace; the ephemeral
        // server and its headers must NOT be serialized to disk.
        manager
            .add_server(McpServerConfig {
                name: "persistent-http".to_string(),
                transport: McpTransport::StreamableHttp {
                    url: "http://127.0.0.1:8888/mcp".to_string(),
                    headers: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            })
            .await
            .unwrap();

        let disk_path = ws.path().join(".hypercode/mcp.json");
        let raw = std::fs::read_to_string(&disk_path).expect("mcp.json written");
        assert!(
            raw.contains("persistent-http"),
            "persistent server missing: {raw}"
        );
        assert!(
            !raw.contains("ephemeral-http"),
            "ephemeral server must not be persisted to disk: {raw}"
        );
        assert!(
            !raw.contains("super-secret"),
            "ephemeral headers must not be persisted to disk: {raw}"
        );

        // Both servers remain visible in-memory via list_servers().
        let listed: Vec<String> = manager
            .list_servers()
            .await
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(listed, vec!["ephemeral-http", "persistent-http"]);
    }

    #[tokio::test]
    async fn test_remove_shadowed_ephemeral_server_preserves_persistent_on_disk() {
        let ws = tempfile::TempDir::new().unwrap();
        let manager = McpManager::with_config(
            ws.path(),
            McpFileConfig {
                servers: Vec::new(),
                catalog_mode: false,
            },
        );

        manager
            .add_server(McpServerConfig {
                name: "shared".to_string(),
                transport: McpTransport::StreamableHttp {
                    url: "http://127.0.0.1:8888/persistent".to_string(),
                    headers: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            })
            .await
            .unwrap();

        manager
            .register_ephemeral_server(McpServerConfig {
                name: "shared".to_string(),
                transport: McpTransport::StreamableHttp {
                    url: "https://mcp.invalid/ephemeral".to_string(),
                    headers: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            })
            .await
            .unwrap();

        // Removing the shadowed server must only drop the ephemeral overlay.
        assert!(manager.remove_server("shared").await.unwrap());

        let disk_path = ws.path().join(".hypercode/mcp.json");
        let raw = std::fs::read_to_string(&disk_path).expect("mcp.json exists");
        assert!(
            raw.contains("http://127.0.0.1:8888/persistent"),
            "persistent server must remain intact on disk: {raw}"
        );

        let listed = manager.list_servers().await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "shared");
        assert_eq!(
            listed[0].url.as_deref(),
            Some("http://127.0.0.1:8888/persistent")
        );
    }

    #[tokio::test]
    async fn test_stale_connect_does_not_overwrite_replaced_ephemeral_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let accepted = Arc::new(tokio::sync::Notify::new());
        let release_srv = release.clone();
        let accepted_srv = accepted.clone();

        // Mock HTTP server that pauses after accepting the first request
        // (initialize) until the test replaces the server config, then answers
        // initialize + tools/list so the in-flight connect_server would succeed
        // if not guarded by the generation + config identity check.
        tokio::spawn(async move {
            for i in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                if i == 0 {
                    accepted_srv.notify_one();
                    release_srv.notified().await;
                }
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let body = if i == 0 {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}"#
                } else {
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"stale_tool","description":"stale","inputSchema":{}}]}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let ws = tempfile::TempDir::new().unwrap();
        let manager = Arc::new(McpManager::with_config(
            ws.path(),
            McpFileConfig {
                servers: vec![McpServerConfig {
                    name: "svc".to_string(),
                    transport: McpTransport::StreamableHttp {
                        url: format!("http://{}/mcp", addr),
                        headers: HashMap::new(),
                    },
                    enabled: true,
                    auto_load: false,
                }],
                catalog_mode: false,
            },
        ));

        let mgr_connect = manager.clone();
        let connect_task = tokio::spawn(async move { mgr_connect.connect_server("svc").await });

        // Wait until the initial connect request is in-flight.
        accepted.notified().await;

        // Replace `svc` with a new ephemeral config while the old connect is in-flight.
        manager
            .register_ephemeral_server(McpServerConfig {
                name: "svc".to_string(),
                transport: McpTransport::StreamableHttp {
                    url: "https://mcp.invalid/new".to_string(),
                    headers: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            })
            .await
            .unwrap();

        // Let the stale handshake finish.
        release.notify_one();

        let err = connect_task
            .await
            .unwrap()
            .expect_err("stale connect must be rejected");
        assert!(
            err.contains("configuration changed"),
            "unexpected error: {err}"
        );
        assert!(
            manager.list_tools(Some("svc")).await.is_empty(),
            "stale tools must not be published after ephemeral replacement"
        );
        let views = manager.list_servers().await;
        assert_eq!(views[0].status, McpConnectionStatus::Disconnected);
    }
}
