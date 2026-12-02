//! MCP configuration management operations.

use crate::mcp::config::{
    validate_server_name, validate_transport, McpFileConfig, McpServerConfig,
};
use std::path::Path;
use tokio::sync::RwLock;

/// Add a new MCP server configuration.
pub async fn add_server(
    config: &RwLock<McpFileConfig>,
    workspace_root: &Path,
    cfg: McpServerConfig,
) -> Result<(), String> {
    validate_server_name(&cfg.name)?;
    validate_transport(&cfg.transport)?;

    let mut c = config.write().await;
    if c.servers.iter().any(|s| s.name == cfg.name) {
        return Err(format!("Server '{}' already exists", cfg.name));
    }
    c.servers.push(cfg);
    c.save_to_workspace(workspace_root)
}

/// Remove an MCP server by name.
pub async fn remove_server(
    config: &RwLock<McpFileConfig>,
    workspace_root: &Path,
    name: &str,
) -> Result<bool, String> {
    let mut c = config.write().await;
    let before = c.servers.len();
    c.servers.retain(|s| s.name != name);
    if c.servers.len() == before {
        return Ok(false);
    }
    c.save_to_workspace(workspace_root)?;
    Ok(true)
}

/// Enable or disable an MCP server.
pub async fn set_enabled(
    config: &RwLock<McpFileConfig>,
    workspace_root: &Path,
    name: &str,
    enabled: bool,
) -> Result<(), String> {
    let mut c = config.write().await;
    let server = c
        .servers
        .iter_mut()
        .find(|s| s.name == name)
        .ok_or(format!("Server '{}' not found", name))?;
    server.enabled = enabled;
    c.save_to_workspace(workspace_root)
}

/// Enable or disable catalog mode.
pub async fn set_catalog_mode(
    config: &RwLock<McpFileConfig>,
    workspace_root: &Path,
    enabled: bool,
) -> Result<(), String> {
    let mut c = config.write().await;
    c.catalog_mode = enabled;
    c.save_to_workspace(workspace_root)
}
