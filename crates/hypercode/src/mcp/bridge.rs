//! Bridge between MCP tools and the HyperCode ToolRegistry.
//!
//! In catalog mode, only three lightweight tools are registered:
//! `discover_tools`, `load_skill`, and `mcp_call_tool`. Full tool schemas
//! are loaded on-demand, preserving prompt-cache prefix stability.

use crate::mcp::client::McpManager;
use crate::tool::ToolRegistry;
use std::sync::Arc;

pub use super::call_tool::McpCallTool;
pub use super::discover::DiscoverToolsTool;
pub use super::load_skill::LoadSkillTool;
pub use super::proxy::McpProxyTool;

/// Sync MCP tools to the tool registry based on catalog mode.
pub async fn sync_mcp_tools_to_registry(manager: &Arc<McpManager>, registry: &mut ToolRegistry) {
    // Unregister existing MCP tools
    registry.unregister("discover_tools");
    registry.unregister("load_skill");
    registry.unregister("mcp_call_tool");

    // Unregister all namespaced MCP tools (including stale ones from removed servers)
    for name in registry.available_tool_names() {
        if name.contains("__") {
            registry.unregister(&name);
        }
    }

    let servers = manager.list_servers().await;

    if manager.is_catalog_mode().await {
        // Catalog mode: register discovery tools only if there are servers or tools
        let has_servers = !servers.is_empty();
        let has_tools = !manager.list_tools(None).await.is_empty();

        if has_servers || has_tools {
            registry.register(DiscoverToolsTool::new(Arc::clone(manager)));
            registry.register(LoadSkillTool::new(Arc::clone(manager)));
            registry.register(McpCallTool::new(Arc::clone(manager)));
        }
    } else {
        // Eager mode: register all tools directly
        let tools = manager.list_tools(None).await;
        for info in tools {
            registry.register(McpProxyTool::new(info, Arc::clone(manager)));
        }
    }
}
