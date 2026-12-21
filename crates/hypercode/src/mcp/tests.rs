//! Tests for MCP bridge: catalog mode, eager mode, timeout, and prompt-cache stability.

use crate::mcp::bridge::sync_mcp_tools_to_registry;
use crate::mcp::client::McpManager;
use crate::mcp::config::{McpConnectionStatus, McpFileConfig, McpServerConfig, McpTransport};
use crate::tool::{ToolContext, ToolRegistry};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

fn mock_stdio_server_script() -> String {
    r#"
import sys, json

def send_response(id, result):
    resp = {"jsonrpc": "2.0", "id": id, "result": result}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()

def send_error(id, message):
    resp = {"jsonrpc": "2.0", "id": id, "error": {"code": -1, "message": message}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()

while True:
    line = sys.stdin.readline()
    if not line:
        break
    try:
        msg = json.loads(line.strip())
    except:
        continue

    if "id" not in msg:
        continue

    method = msg.get("method", "")
    msg_id = msg["id"]

    if method == "initialize":
        send_response(msg_id, {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "mock", "version": "1.0.0"}
        })
    elif method == "tools/list":
        send_response(msg_id, {
            "tools": [{
                "name": "echo",
                "description": "Echo back the input text",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": {"type": "string", "description": "Text to echo"}
                    },
                    "required": ["text"]
                }
            }]
        })
    elif method == "tools/call":
        params = msg.get("params", {})
        tool_name = params.get("name", "")
        args = params.get("arguments", {})
        if tool_name == "echo":
            text = args.get("text", "")
            send_response(msg_id, {
                "content": [{"type": "text", "text": "echo: " + text}]
            })
        else:
            send_error(msg_id, "Unknown tool: " + tool_name)
"#
    .to_string()
}

fn mock_slow_server_script() -> String {
    r#"
import sys, json, time

def send_response(id, result):
    resp = {"jsonrpc": "2.0", "id": id, "result": result}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()

line = sys.stdin.readline()
time.sleep(5)
msg = json.loads(line.strip())
send_response(msg["id"], {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "slow", "version": "1.0.0"}})
"#
    .to_string()
}

fn make_manager() -> McpManager {
    let tmp = std::env::temp_dir().join(format!(
        "hypercode-mcp-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&tmp);
    McpManager::load_for_workspace(tmp)
}

#[tokio::test]
async fn test_connect_list_call_disconnect() {
    let manager = make_manager();
    let script = mock_stdio_server_script();

    let cfg = McpServerConfig {
        name: "mock".to_string(),
        transport: McpTransport::Stdio {
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), script],
            env: HashMap::new(),
        },
        enabled: true,
        auto_load: false,
    };
    manager.add_server(cfg).await.unwrap();

    let tools = manager.connect_server("mock").await.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].namespaced_name, "mock__echo");

    let listed = manager.list_tools(None).await;
    assert_eq!(listed.len(), 1);

    let result = manager
        .call_tool("mock__echo", json!({"text": "hello"}))
        .await
        .unwrap();
    assert!(result.contains("echo: hello"));

    manager.disconnect_server("mock").await.unwrap();
    let listed = manager.list_tools(None).await;
    assert_eq!(listed.len(), 0);
}

#[tokio::test]
async fn test_timeout_handling() {
    let manager = make_manager().with_timeout(Duration::from_millis(200));
    let script = mock_slow_server_script();

    let cfg = McpServerConfig {
        name: "slow".to_string(),
        transport: McpTransport::Stdio {
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), script],
            env: HashMap::new(),
        },
        enabled: true,
        auto_load: false,
    };
    manager.add_server(cfg).await.unwrap();

    let result = manager.connect_server("slow").await;
    assert!(result.is_err());

    let servers = manager.list_servers().await;
    let slow_server = servers.iter().find(|s| s.name == "slow").unwrap();
    match &slow_server.status {
        McpConnectionStatus::Error { .. } => {}
        McpConnectionStatus::Disconnected => {}
        other => panic!("Expected Error or Disconnected status, got {:?}", other),
    }
}

#[tokio::test]
async fn test_catalog_mode_prompt_cache_stability() {
    let manager = Arc::new(make_manager());
    manager.set_catalog_mode(true).await.unwrap();

    let script = mock_stdio_server_script();
    let cfg = McpServerConfig {
        name: "mock".to_string(),
        transport: McpTransport::Stdio {
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), script],
            env: HashMap::new(),
        },
        enabled: true,
        auto_load: false,
    };
    manager.add_server(cfg).await.unwrap();
    manager.connect_server("mock").await.unwrap();

    let mut registry = ToolRegistry::new();
    sync_mcp_tools_to_registry(&manager, &mut registry).await;

    let names = registry.available_tool_names();
    assert!(names.contains(&"discover_tools".to_string()));
    assert!(names.contains(&"load_skill".to_string()));
    assert!(names.contains(&"mcp_call_tool".to_string()));
    assert!(!names.contains(&"mock__echo".to_string()));

    let defs_before = registry.definitions();

    let ctx = ToolContext::new(std::env::temp_dir());

    let discover = registry.get("discover_tools").unwrap();
    let result = discover.execute(json!({}), &ctx).await;
    assert!(!result.is_error);
    assert!(result.content.contains("mock__echo"));

    let load = registry.get("load_skill").unwrap();
    let result = load.execute(json!({"name": "mock__echo"}), &ctx).await;
    assert!(!result.is_error);
    assert!(result.content.contains("input_schema"));
    assert!(result.content.contains("text"));

    let loaded = manager.loaded_skills().await;
    assert!(loaded.contains(&"mock__echo".to_string()));

    let defs_after = registry.definitions();
    assert_eq!(defs_before, defs_after);

    let call = registry.get("mcp_call_tool").unwrap();
    let result = call
        .execute(
            json!({"name": "mock__echo", "arguments": {"text": "world"}}),
            &ctx,
        )
        .await;
    assert!(!result.is_error);
    assert!(result.content.contains("echo: world"));
}

#[tokio::test]
async fn test_eager_mode() {
    let manager = Arc::new(make_manager());
    manager.set_catalog_mode(false).await.unwrap();

    let script = mock_stdio_server_script();
    let cfg = McpServerConfig {
        name: "mock".to_string(),
        transport: McpTransport::Stdio {
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), script],
            env: HashMap::new(),
        },
        enabled: true,
        auto_load: false,
    };
    manager.add_server(cfg).await.unwrap();
    manager.connect_server("mock").await.unwrap();

    let mut registry = ToolRegistry::new();
    sync_mcp_tools_to_registry(&manager, &mut registry).await;

    let names = registry.available_tool_names();
    assert!(names.contains(&"mock__echo".to_string()));
    assert!(!names.contains(&"discover_tools".to_string()));

    manager.disconnect_server("mock").await.unwrap();
    sync_mcp_tools_to_registry(&manager, &mut registry).await;

    let names = registry.available_tool_names();
    assert!(!names.contains(&"mock__echo".to_string()));
}

#[tokio::test]
async fn test_disable_clears_tools_and_blocks_calls() {
    let manager = Arc::new(make_manager());
    manager.set_catalog_mode(false).await.unwrap();

    let script = mock_stdio_server_script();
    let cfg = McpServerConfig {
        name: "mock".to_string(),
        transport: McpTransport::Stdio {
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), script],
            env: HashMap::new(),
        },
        enabled: true,
        auto_load: false,
    };
    manager.add_server(cfg).await.unwrap();
    manager.connect_server("mock").await.unwrap();

    // Verify connected and tools available
    let tools = manager.list_tools(None).await;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].namespaced_name, "mock__echo");

    // Disable the server
    manager.set_enabled("mock", false).await.unwrap();

    // Verify tools are cleared from runtime
    let tools = manager.list_tools(None).await;
    assert_eq!(tools.len(), 0);

    // Verify sync unregisters tools from registry
    let mut registry = ToolRegistry::new();
    sync_mcp_tools_to_registry(&manager, &mut registry).await;
    let names = registry.available_tool_names();
    assert!(!names.contains(&"mock__echo".to_string()));

    // Verify call_tool returns error for disabled server
    let result = manager
        .call_tool("mock__echo", json!({"text": "hello"}))
        .await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("disabled"));
}

#[tokio::test]
async fn test_stale_tools_removed_after_server_removal() {
    let manager = Arc::new(make_manager());
    manager.set_catalog_mode(false).await.unwrap();

    let script = mock_stdio_server_script();
    let cfg = McpServerConfig {
        name: "mock".to_string(),
        transport: McpTransport::Stdio {
            command: "python3".to_string(),
            args: vec!["-u".to_string(), "-c".to_string(), script],
            env: HashMap::new(),
        },
        enabled: true,
        auto_load: false,
    };
    manager.add_server(cfg).await.unwrap();
    manager.connect_server("mock").await.unwrap();

    // Sync tools to registry
    let mut registry = ToolRegistry::new();
    sync_mcp_tools_to_registry(&manager, &mut registry).await;
    let names = registry.available_tool_names();
    assert!(names.contains(&"mock__echo".to_string()));

    // Remove the server (not just disconnect)
    manager.remove_server("mock").await.unwrap();

    // Sync again - stale tools should be removed
    sync_mcp_tools_to_registry(&manager, &mut registry).await;
    let names = registry.available_tool_names();
    assert!(!names.contains(&"mock__echo".to_string()));
}

#[tokio::test]
async fn test_with_config_does_not_persist() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = McpFileConfig {
        catalog_mode: true,
        servers: vec![McpServerConfig {
            name: "echo".to_string(),
            transport: McpTransport::Stdio {
                command: "echo".to_string(),
                args: vec![],
                env: HashMap::new(),
            },
            enabled: true,
            auto_load: false,
        }],
    };
    let manager = McpManager::with_config(tmp.path(), cfg);
    assert_eq!(manager.list_servers().await.len(), 1);
    assert!(!McpFileConfig::workspace_config_path(tmp.path()).exists());
}
