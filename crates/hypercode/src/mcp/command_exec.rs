//! Execution of `/mcp` slash command subcommands.

use crate::agent::Agent;
use crate::mcp::command_parse::McpSubcommand;
use crate::mcp::config::{McpServerConfig, McpTransport};

/// Execute an `/mcp` subcommand and return a human-readable result string.
pub async fn execute_mcp_subcommand(agent: &mut Agent, sub: McpSubcommand) -> String {
    match sub {
        McpSubcommand::List => {
            let servers = agent.mcp_manager().list_servers().await;
            if servers.is_empty() {
                "No MCP servers configured.".to_string()
            } else {
                let mut lines = vec!["Configured MCP servers:".to_string()];
                for s in servers {
                    let status = match s.status {
                        crate::mcp::McpConnectionStatus::Connected => "connected".to_string(),
                        crate::mcp::McpConnectionStatus::Disconnected => "disconnected".to_string(),
                        crate::mcp::McpConnectionStatus::Error { ref message } => {
                            format!("error: {}", message)
                        }
                    };
                    lines.push(format!(
                        "  {} ({}) - {} tools - {}",
                        s.name, s.transport_type, s.tool_count, status
                    ));
                }
                lines.join("\n")
            }
        }
        McpSubcommand::Tools { name } => {
            let tools = agent.mcp_manager().list_tools(name.as_deref()).await;
            if tools.is_empty() {
                if let Some(ref n) = name {
                    format!("No tools found for server '{}'.", n)
                } else {
                    "No MCP tools available.".to_string()
                }
            } else {
                let mut lines = vec!["Available MCP tools:".to_string()];
                for t in tools {
                    lines.push(format!("  {} - {}", t.namespaced_name, t.description));
                }
                lines.join("\n")
            }
        }
        McpSubcommand::Add {
            name,
            transport_json,
        } => match serde_json::from_str::<McpTransport>(&transport_json) {
            Ok(McpTransport::Sse { .. }) => {
                "SSE transport is not supported yet. Use 'streamable_http' or 'gateway' instead."
                    .to_string()
            }
            Ok(transport) => {
                let cfg = McpServerConfig {
                    name: name.clone(),
                    transport,
                    enabled: true,
                    auto_load: false,
                };
                match agent.mcp_manager().add_server(cfg).await {
                    Ok(()) => format!("Added MCP server '{}'.", name),
                    Err(e) => format!("Failed to add server '{}': {}", name, e),
                }
            }
            Err(e) => format!("Invalid transport JSON: {}", e),
        },
        McpSubcommand::Remove { name } => match agent.mcp_manager().remove_server(&name).await {
            Ok(true) => format!("Removed MCP server '{}'.", name),
            Ok(false) => format!("Server '{}' not found.", name),
            Err(e) => format!("Failed to remove server '{}': {}", name, e),
        },
        McpSubcommand::Enable { name } => {
            match agent.mcp_manager().set_enabled(&name, true).await {
                Ok(()) => format!("Enabled MCP server '{}'.", name),
                Err(e) => format!("Failed to enable server '{}': {}", name, e),
            }
        }
        McpSubcommand::Disable { name } => {
            match agent.mcp_manager().set_enabled(&name, false).await {
                Ok(()) => {
                    agent.sync_mcp_tools().await;
                    format!("Disabled MCP server '{}'.", name)
                }
                Err(e) => format!("Failed to disable server '{}': {}", name, e),
            }
        }
        McpSubcommand::Connect { name } => match agent.mcp_manager().connect_server(&name).await {
            Ok(tools) => {
                agent.sync_mcp_tools().await;
                format!(
                    "Connected to '{}' and loaded {} tool(s).",
                    name,
                    tools.len()
                )
            }
            Err(e) => format!("Failed to connect to '{}': {}", name, e),
        },
        McpSubcommand::Disconnect { name } => {
            match agent.mcp_manager().disconnect_server(&name).await {
                Ok(()) => {
                    agent.sync_mcp_tools().await;
                    format!("Disconnected from '{}'.", name)
                }
                Err(e) => format!("Failed to disconnect from '{}': {}", name, e),
            }
        }
        McpSubcommand::Reload { name } => {
            if let Some(ref n) = name {
                match agent.mcp_manager().reload_server(n).await {
                    Ok(tools) => {
                        agent.sync_mcp_tools().await;
                        format!("Reloaded '{}' and loaded {} tool(s).", n, tools.len())
                    }
                    Err(e) => format!("Failed to reload '{}': {}", n, e),
                }
            } else {
                // Reload config from disk first so edits to mcp.json take effect
                let server_count = agent.mcp_manager().reload_from_disk().await;
                let results = agent.mcp_manager().reload_all().await;
                agent.sync_mcp_tools().await;
                let mut lines = vec![format!(
                    "Reloaded MCP config from disk ({} server(s)) and reconnected all servers:",
                    server_count
                )];
                for (n, result) in results {
                    match result {
                        Ok(count) => lines.push(format!("  {}: {} tools", n, count)),
                        Err(e) => lines.push(format!("  {}: error - {}", n, e)),
                    }
                }
                lines.join("\n")
            }
        }
        McpSubcommand::CatalogMode { enabled } => match enabled {
            Some(true) => match agent.mcp_manager().set_catalog_mode(true).await {
                Ok(()) => "Catalog mode enabled.".to_string(),
                Err(e) => format!("Failed to enable catalog mode: {}", e),
            },
            Some(false) => match agent.mcp_manager().set_catalog_mode(false).await {
                Ok(()) => "Catalog mode disabled.".to_string(),
                Err(e) => format!("Failed to disable catalog mode: {}", e),
            },
            None => {
                let current = agent.mcp_manager().is_catalog_mode().await;
                if current {
                    "Catalog mode is currently enabled.".to_string()
                } else {
                    "Catalog mode is currently disabled.".to_string()
                }
            }
        },
        McpSubcommand::Inspect { name } => {
            let servers = agent.mcp_manager().list_servers().await;
            match servers.iter().find(|s| s.name == name) {
                Some(s) => {
                    let status = match s.status {
                        crate::mcp::McpConnectionStatus::Connected => "connected".to_string(),
                        crate::mcp::McpConnectionStatus::Disconnected => "disconnected".to_string(),
                        crate::mcp::McpConnectionStatus::Error { ref message } => {
                            format!("error: {}", message)
                        }
                    };
                    format!(
                        "Server: {}\nTransport: {}\nStatus: {}\nTools: {}\nEnabled: {}\nAuto-load: {}",
                        s.name, s.transport_type, status, s.tool_count, s.enabled, s.auto_load
                    )
                }
                None => format!("Server '{}' not found.", name),
            }
        }
    }
}
