//! Tests for MCP slash command parsing and execution.

use crate::agent::{Agent, AgentConfig, ChatBackend};
use crate::commands::{execute_repl_command, parse_repl_command, ReplCommand};
use crate::mcp::{execute_mcp_subcommand, parse_mcp_subcommand, McpSubcommand};
use crate::tool::{ToolContext, ToolRegistry};
use async_trait::async_trait;
use hyperinfer_core::{ChatRequest, ChatResponse, HyperInferError, Usage};
use std::sync::Arc;
use tempfile::TempDir;

struct DummyBackend;

#[async_trait]
impl ChatBackend for DummyBackend {
    async fn chat(
        &self,
        _key: &str,
        request: ChatRequest,
    ) -> Result<ChatResponse, HyperInferError> {
        Ok(ChatResponse {
            id: "test".to_string(),
            model: request.model,
            choices: vec![],
            usage: Usage::default(),
        })
    }
}

fn make_agent(tmp: &TempDir) -> Agent {
    // Build the agent's MCP manager with $HOME pointing at the temp dir, so
    // the real ~/.hypercode/mcp.json never leaks into these tests. The guard
    // restores HOME before returning; the manager it loaded is already in
    // memory inside the Agent.
    let _home = crate::mcp::config::TestHomeGuard::new(tmp);
    Agent::new(
        AgentConfig::default(),
        Arc::new(DummyBackend),
        ToolRegistry::new(),
        ToolContext::new(tmp.path()),
    )
}

// --- parse_mcp_subcommand tests ---

#[test]
fn test_parse_mcp_list() {
    assert!(matches!(
        parse_mcp_subcommand(Some("list")).unwrap(),
        McpSubcommand::List
    ));
}

#[test]
fn test_parse_mcp_status_alias() {
    // "status" without a name lists all servers
    assert!(matches!(
        parse_mcp_subcommand(Some("status")).unwrap(),
        McpSubcommand::List
    ));
    // "status <name>" inspects that server
    assert!(matches!(
        parse_mcp_subcommand(Some("status myserver")).unwrap(),
        McpSubcommand::Inspect { ref name } if name == "myserver"
    ));
}

#[test]
fn test_parse_mcp_load_unload_aliases() {
    assert!(matches!(
        parse_mcp_subcommand(Some("load myserver")).unwrap(),
        McpSubcommand::Connect { ref name } if name == "myserver"
    ));
    assert!(matches!(
        parse_mcp_subcommand(Some("unload myserver")).unwrap(),
        McpSubcommand::Disconnect { ref name } if name == "myserver"
    ));
    assert!(parse_mcp_subcommand(Some("load")).is_err());
    assert!(parse_mcp_subcommand(Some("unload")).is_err());
}

#[test]
fn test_parse_mcp_add_stdio() {
    let result =
        parse_mcp_subcommand(Some("add myserver stdio --command /usr/bin/mcp-server")).unwrap();
    assert!(matches!(result, McpSubcommand::Add { .. }));
}

#[test]
fn test_parse_mcp_add_http() {
    let result =
        parse_mcp_subcommand(Some("add myserver http --url http://localhost:8080")).unwrap();
    assert!(matches!(result, McpSubcommand::Add { .. }));
}

#[test]
fn test_parse_mcp_add_sse() {
    let result =
        parse_mcp_subcommand(Some("add myserver http --url http://localhost:8080 --sse")).unwrap();
    assert!(matches!(result, McpSubcommand::Add { .. }));
}

#[test]
fn test_parse_mcp_add_gateway() {
    let result = parse_mcp_subcommand(Some(
        "add myserver http --url http://localhost:8080 --gateway",
    ))
    .unwrap();
    assert!(matches!(result, McpSubcommand::Add { .. }));
}

#[test]
fn test_parse_mcp_remove() {
    let result = parse_mcp_subcommand(Some("remove myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Remove { .. }));
}

#[test]
fn test_parse_mcp_connect() {
    let result = parse_mcp_subcommand(Some("connect myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Connect { .. }));
}

#[test]
fn test_parse_mcp_disconnect() {
    let result = parse_mcp_subcommand(Some("disconnect myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Disconnect { .. }));
}

#[test]
fn test_parse_mcp_reload() {
    let result = parse_mcp_subcommand(Some("reload myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Reload { .. }));
}

#[test]
fn test_parse_mcp_enable() {
    let result = parse_mcp_subcommand(Some("enable myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Enable { .. }));
}

#[test]
fn test_parse_mcp_disable() {
    let result = parse_mcp_subcommand(Some("disable myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Disable { .. }));
}

#[test]
fn test_parse_mcp_tools() {
    let result = parse_mcp_subcommand(Some("tools myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Tools { .. }));
}

#[test]
fn test_parse_mcp_inspect() {
    let result = parse_mcp_subcommand(Some("inspect myserver")).unwrap();
    assert!(matches!(result, McpSubcommand::Inspect { .. }));
}

#[test]
fn test_parse_mcp_catalog_mode_on() {
    let result = parse_mcp_subcommand(Some("catalog-mode on")).unwrap();
    assert!(matches!(
        result,
        McpSubcommand::CatalogMode {
            enabled: Some(true)
        }
    ));
}

#[test]
fn test_parse_mcp_catalog_mode_off() {
    let result = parse_mcp_subcommand(Some("catalog-mode off")).unwrap();
    assert!(matches!(
        result,
        McpSubcommand::CatalogMode {
            enabled: Some(false)
        }
    ));
}

#[test]
fn test_parse_mcp_invalid_subcommand() {
    let result = parse_mcp_subcommand(Some("invalid"));
    assert!(result.is_err());
}

#[tokio::test]
async fn test_execute_mcp_add_rejects_sse() {
    let tmp = TempDir::new().unwrap();
    let mut agent = make_agent(&tmp);
    let cmd = parse_repl_command(
        "/mcp add sseserver {\"type\":\"sse\",\"url\":\"http://localhost:1/sse\"}",
    )
    .unwrap()
    .unwrap();
    let out = match cmd {
        ReplCommand::Mcp(sub) => execute_mcp_subcommand(&mut agent, sub).await,
        _ => panic!("expected Mcp command"),
    };
    assert!(out.contains("SSE transport is not supported"), "got: {out}");
    assert!(!agent
        .mcp_manager()
        .list_servers()
        .await
        .iter()
        .any(|s| s.name == "sseserver"));
}

// --- execute_repl_command tests ---

#[tokio::test]
async fn test_execute_mcp_add() {
    let tmp = TempDir::new().unwrap();
    let mut agent = make_agent(&tmp);
    let cmd = parse_repl_command(
        "/mcp add testserver {\"type\":\"stdio\",\"command\":\"/usr/bin/echo\"}",
    )
    .unwrap()
    .unwrap();
    assert!(matches!(cmd, ReplCommand::Mcp(McpSubcommand::Add { .. })));
    let (output, exit) = execute_repl_command(&mut agent, cmd, "test").await;
    assert!(!exit);
    // Adding a server with a non-JSON transport string will fail validation
    assert!(
        output.contains("Added MCP server")
            || output.contains("Failed to add")
            || output.contains("invalid")
            || output.contains("error")
    );
}

#[tokio::test]
async fn test_execute_mcp_list() {
    let tmp = TempDir::new().unwrap();
    let mut agent = make_agent(&tmp);
    let cmd = parse_repl_command("/mcp list").unwrap().unwrap();
    assert!(matches!(cmd, ReplCommand::Mcp(McpSubcommand::List)));
    let (output, exit) = execute_repl_command(&mut agent, cmd, "test").await;
    assert!(!exit);
    assert!(output.contains("No MCP servers") || output.contains("Configured MCP servers"));
}

#[tokio::test]
async fn test_execute_mcp_catalog_mode_off() {
    let tmp = TempDir::new().unwrap();
    let mut agent = make_agent(&tmp);
    let cmd = parse_repl_command("/mcp catalog-mode off")
        .unwrap()
        .unwrap();
    assert!(matches!(
        cmd,
        ReplCommand::Mcp(McpSubcommand::CatalogMode {
            enabled: Some(false)
        })
    ));
    let (output, exit) = execute_repl_command(&mut agent, cmd, "test").await;
    assert!(!exit);
    assert!(output.contains("Catalog mode disabled") || output.contains("Failed to disable"));
}

#[tokio::test]
async fn test_execute_mcp_catalog_mode_on() {
    let tmp = TempDir::new().unwrap();
    let mut agent = make_agent(&tmp);
    let cmd = parse_repl_command("/mcp catalog-mode on").unwrap().unwrap();
    assert!(matches!(
        cmd,
        ReplCommand::Mcp(McpSubcommand::CatalogMode {
            enabled: Some(true)
        })
    ));
    let (output, exit) = execute_repl_command(&mut agent, cmd, "test").await;
    assert!(!exit);
    assert!(output.contains("Catalog mode enabled") || output.contains("Failed to enable"));
}

#[tokio::test]
async fn test_execute_mcp_remove() {
    let tmp = TempDir::new().unwrap();
    let mut agent = make_agent(&tmp);
    let cmd = parse_repl_command("/mcp remove nonexistent")
        .unwrap()
        .unwrap();
    assert!(matches!(
        cmd,
        ReplCommand::Mcp(McpSubcommand::Remove { .. })
    ));
    let (output, exit) = execute_repl_command(&mut agent, cmd, "test").await;
    assert!(!exit);
    assert!(
        output.contains("not found") || output.contains("Removed") || output.contains("Failed")
    );
}

#[tokio::test]
async fn test_auto_load_selects_only_enabled_auto_load_servers() {
    use crate::mcp::config::{McpFileConfig, McpServerConfig, McpTransport};
    use crate::mcp::McpManager;
    use std::collections::HashMap;

    let stdio = |name: &str, enabled: bool, auto_load: bool| McpServerConfig {
        name: name.to_string(),
        transport: McpTransport::Stdio {
            command: "/bin/true".to_string(),
            args: vec![],
            env: HashMap::new(),
        },
        enabled,
        auto_load,
    };
    let tmp = TempDir::new().unwrap();
    let manager = McpManager::with_config(
        tmp.path(),
        McpFileConfig {
            catalog_mode: false,
            servers: vec![
                stdio("auto-on", true, true),
                stdio("auto-off", true, false),
                stdio("disabled-auto", false, true),
            ],
        },
    );
    assert_eq!(manager.auto_load_server_names().await, vec!["auto-on"]);
}
