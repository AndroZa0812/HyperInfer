//! MCP server connection and tool call operations.

use crate::mcp::config::{McpConnectionStatus, McpTransport};
use crate::mcp::jsonrpc::{http_jsonrpc, stdio_jsonrpc_session};
use crate::mcp::tools::{format_call_result, parse_tools_result, McpToolInfo};
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::RwLock;

/// Runtime state for a connected MCP server.
#[derive(Debug, Clone)]
pub struct ServerRuntime {
    pub status: McpConnectionStatus,
    pub tools: Vec<McpToolInfo>,
}

/// Connect to an MCP server and load its tools.
pub async fn connect_server(
    name: &str,
    server: &crate::mcp::config::McpServerConfig,
    runtime: &RwLock<HashMap<String, ServerRuntime>>,
    http: &reqwest::Client,
    timeout: Duration,
) -> Result<Vec<McpToolInfo>, String> {
    let result = match &server.transport {
        McpTransport::Stdio { command, args, env } => tokio::time::timeout(
            timeout,
            stdio_jsonrpc_session(command, args, env, "tools/list", json!({})),
        )
        .await
        .map_err(|_| format!("Timeout connecting to '{}'", name))?,
        McpTransport::StreamableHttp { url, headers } | McpTransport::Gateway { url, headers } => {
            tokio::time::timeout(
                timeout,
                http_jsonrpc(http, url, headers, "tools/list", json!({})),
            )
            .await
            .map_err(|_| format!("Timeout connecting to '{}'", name))?
        }
        McpTransport::Sse { .. } => Err(format!(
            "SSE event-stream handshake is not supported for direct JSON-RPC POST. \
             Use 'streamable_http' or 'gateway' transport instead for server '{}'.",
            name
        )),
    };

    match result {
        Ok(resp) => {
            let tools = parse_tools_result(name, &resp)?;
            runtime.write().await.insert(
                name.to_string(),
                ServerRuntime {
                    status: McpConnectionStatus::Connected,
                    tools: tools.clone(),
                },
            );
            Ok(tools)
        }
        Err(e) => {
            runtime.write().await.insert(
                name.to_string(),
                ServerRuntime {
                    status: McpConnectionStatus::Error { message: e.clone() },
                    tools: Vec::new(),
                },
            );
            Err(e)
        }
    }
}

/// Disconnect from an MCP server.
pub async fn disconnect_server(
    name: &str,
    runtime: &RwLock<HashMap<String, ServerRuntime>>,
) -> Result<(), String> {
    let mut rt = runtime.write().await;
    if let Some(entry) = rt.get_mut(name) {
        entry.status = McpConnectionStatus::Disconnected;
        entry.tools.clear();
    }
    Ok(())
}

/// Call a tool by its namespaced name.
pub async fn call_tool(
    namespaced_name: &str,
    arguments: serde_json::Value,
    server: &crate::mcp::config::McpServerConfig,
    http: &reqwest::Client,
    timeout: Duration,
) -> Result<String, String> {
    let parts: Vec<&str> = namespaced_name.split("__").collect();
    if parts.len() != 2 {
        return Err(format!(
            "Invalid namespaced tool name '{}', expected 'server__tool'",
            namespaced_name
        ));
    }
    let server_name = parts[0];
    if !server.enabled {
        return Err(format!("MCP server '{}' is disabled", server_name));
    }
    let tool_name = parts[1];
    let params = json!({ "name": tool_name, "arguments": arguments });

    let result = match &server.transport {
        McpTransport::Stdio { command, args, env } => tokio::time::timeout(
            timeout,
            stdio_jsonrpc_session(command, args, env, "tools/call", params),
        )
        .await
        .map_err(|_| format!("Timeout calling tool '{}'", namespaced_name))?,
        McpTransport::StreamableHttp { url, headers } | McpTransport::Gateway { url, headers } => {
            tokio::time::timeout(
                timeout,
                http_jsonrpc(http, url, headers, "tools/call", params),
            )
            .await
            .map_err(|_| format!("Timeout calling tool '{}'", namespaced_name))?
        }
        McpTransport::Sse { .. } => Err(format!(
            "SSE event-stream handshake is not supported for direct JSON-RPC POST. \
             Use 'streamable_http' or 'gateway' transport instead for tool '{}'.",
            namespaced_name
        )),
    };

    match result {
        Ok(resp) => format_call_result(&resp),
        Err(e) => Err(e),
    }
}
