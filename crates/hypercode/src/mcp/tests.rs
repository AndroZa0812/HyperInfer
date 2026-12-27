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

// --- HYP-157: Non-blocking auto_load and dirty flag tests ---

#[tokio::test]
async fn test_auto_load_parallel_independent() {
    // Two servers: one fast (immediate), one slow (sleeps). Both should
    // connect in parallel; the fast one should not wait for the slow one.
    let fast_script = r#"
import sys, json
def send(id, result):
    resp = {"jsonrpc": "2.0", "id": id, "result": result}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
while True:
    line = sys.stdin.readline()
    if not line: break
    try:
        msg = json.loads(line.strip())
    except: continue
    if "id" not in msg: continue
    if msg.get("method") == "initialize":
        send(msg["id"], {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "fast", "version": "1.0.0"}})
    elif msg.get("method") == "tools/list":
        send(msg["id"], {"tools": [{"name": "fast_tool", "description": "fast", "inputSchema": {"type": "object"}}]})
    elif msg.get("method") == "notifications/initialized":
        pass
"#;

    let tmp = tempfile::TempDir::new().unwrap();
    let gate_path = tmp.path().join("release_slow.gate");
    let slow_script = format!(
        r#"
import sys, json, time, os
gate = {gate:?}
def send(id, result):
    resp = {{"jsonrpc": "2.0", "id": id, "result": result}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
while not os.path.exists(gate):
    time.sleep(0.02)
while True:
    line = sys.stdin.readline()
    if not line: break
    try:
        msg = json.loads(line.strip())
    except: continue
    if "id" not in msg: continue
    if msg.get("method") == "initialize":
        send(msg["id"], {{"protocolVersion": "2024-11-05", "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "slow", "version": "1.0.0"}}}})
    elif msg.get("method") == "tools/list":
        send(msg["id"], {{"tools": [{{"name": "slow_tool", "description": "slow", "inputSchema": {{"type": "object"}}}}]}})
    elif msg.get("method") == "notifications/initialized":
        pass
"#,
        gate = gate_path.to_string_lossy().to_string()
    );

    let cfg = McpFileConfig {
        catalog_mode: false,
        servers: vec![
            McpServerConfig {
                name: "slow".to_string(),
                transport: McpTransport::Stdio {
                    command: "python3".to_string(),
                    args: vec!["-u".to_string(), "-c".to_string(), slow_script],
                    env: HashMap::new(),
                },
                enabled: true,
                auto_load: true,
            },
            McpServerConfig {
                name: "fast".to_string(),
                transport: McpTransport::Stdio {
                    command: "python3".to_string(),
                    args: vec!["-u".to_string(), "-c".to_string(), fast_script.to_string()],
                    env: HashMap::new(),
                },
                enabled: true,
                auto_load: true,
            },
        ],
    };
    let manager = std::sync::Arc::new(McpManager::with_config(tmp.path(), cfg));

    // Mirror interactive startup: spawn each auto_load server independently
    // and return immediately without blocking on slow handshakes.
    let names = manager.auto_load_server_names().await;
    assert_eq!(names, vec!["slow", "fast"]);
    let handles: Vec<_> = names
        .into_iter()
        .map(|name| {
            let mgr = std::sync::Arc::clone(&manager);
            tokio::spawn(async move { (name.clone(), mgr.connect_server(&name).await) })
        })
        .collect();

    // Wait for `fast` to become connected BEFORE releasing the `slow` gate.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let tools = manager.list_tools(None).await;
        if tools.iter().any(|t| t.name == "fast_tool") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fast server did not connect while slow server was gated"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    // Slow server must still be blocked on the gate (proving true non-blocking independence).
    assert!(
        !manager
            .list_tools(None)
            .await
            .iter()
            .any(|t| t.name == "slow_tool"),
        "slow server should still be gated"
    );

    // Release the gate and confirm both background tasks complete cleanly.
    std::fs::write(&gate_path, "go").unwrap();
    for handle in handles {
        let (name, res) = handle.await.unwrap();
        assert!(res.is_ok(), "Server {} failed: {:?}", name, res);
    }
    let tools = manager.list_tools(None).await;
    assert!(tools.iter().any(|t| t.name == "fast_tool"));
    assert!(tools.iter().any(|t| t.name == "slow_tool"));
}

#[tokio::test]
async fn test_dirty_flag_set_on_connect() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = McpFileConfig {
        catalog_mode: false,
        servers: vec![McpServerConfig {
            name: "test".to_string(),
            transport: McpTransport::Stdio {
                command: "/bin/true".to_string(),
                args: vec![],
                env: HashMap::new(),
            },
            enabled: true,
            auto_load: false,
        }],
    };
    let manager = McpManager::with_config(tmp.path(), cfg);

    // Initially not dirty
    assert!(!manager.is_dirty());

    // Connect (will fail because /bin/true exits immediately, but that's fine)
    let _ = manager.connect_server("test").await;

    // Should be dirty after connect attempt
    assert!(manager.is_dirty());

    // Clear dirty
    manager.clear_dirty();
    assert!(!manager.is_dirty());
}

#[tokio::test]
async fn test_dirty_flag_set_on_disconnect() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = McpFileConfig {
        catalog_mode: false,
        servers: vec![McpServerConfig {
            name: "test".to_string(),
            transport: McpTransport::Stdio {
                command: "/bin/true".to_string(),
                args: vec![],
                env: HashMap::new(),
            },
            enabled: true,
            auto_load: false,
        }],
    };
    let manager = McpManager::with_config(tmp.path(), cfg);

    manager.clear_dirty();
    let _ = manager.disconnect_server("test").await;
    assert!(manager.is_dirty());
}

#[tokio::test]
async fn test_reload_from_disk_picks_up_new_server() {
    let tmp = tempfile::TempDir::new().unwrap();

    // Write initial config with one server
    let initial = McpFileConfig {
        catalog_mode: false,
        servers: vec![McpServerConfig {
            name: "original".to_string(),
            transport: McpTransport::Stdio {
                command: "/bin/true".to_string(),
                args: vec![],
                env: HashMap::new(),
            },
            enabled: true,
            auto_load: false,
        }],
    };
    let config_path = McpFileConfig::workspace_config_path(tmp.path());
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &config_path,
        serde_json::to_string_pretty(&initial).unwrap(),
    )
    .unwrap();

    let manager = McpManager::load_for_workspace(tmp.path());
    let initial_servers = manager.list_servers().await;
    let initial_count = initial_servers.len();
    assert!(initial_servers.iter().any(|s| s.name == "original"));
    assert!(!initial_servers.iter().any(|s| s.name == "new_server"));

    // Write updated config with two servers
    let updated = McpFileConfig {
        catalog_mode: false,
        servers: vec![
            McpServerConfig {
                name: "original".to_string(),
                transport: McpTransport::Stdio {
                    command: "/bin/true".to_string(),
                    args: vec![],
                    env: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            },
            McpServerConfig {
                name: "new_server".to_string(),
                transport: McpTransport::Stdio {
                    command: "/bin/true".to_string(),
                    args: vec![],
                    env: HashMap::new(),
                },
                enabled: true,
                auto_load: false,
            },
        ],
    };
    std::fs::write(
        &config_path,
        serde_json::to_string_pretty(&updated).unwrap(),
    )
    .unwrap();

    // Reload from disk
    let count = manager.reload_from_disk().await;
    assert_eq!(count, initial_count + 1);
    let reloaded_servers = manager.list_servers().await;
    assert_eq!(reloaded_servers.len(), initial_count + 1);
    assert!(reloaded_servers.iter().any(|s| s.name == "original"));
    assert!(reloaded_servers.iter().any(|s| s.name == "new_server"));

    // Should be dirty after reload
    assert!(manager.is_dirty());
}
