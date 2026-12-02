//! discover_tools: List available MCP tools with optional filtering.

use crate::mcp::client::McpManager;
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use serde_json::json;
use std::sync::Arc;

pub struct DiscoverToolsTool {
    manager: Arc<McpManager>,
}

impl DiscoverToolsTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for DiscoverToolsTool {
    fn name(&self) -> &str {
        "discover_tools"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "discover_tools".to_string(),
            description:
                "List available MCP tools with optional filtering by query or server name."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Case-insensitive substring match against tool name, server, or description."
                    },
                    "server": {
                        "type": "string",
                        "description": "Filter by server name."
                    }
                }
            }),
        }
    }

    fn requires_approval(&self) -> bool {
        false
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(|s| s.to_lowercase());
        let server_filter = args.get("server").and_then(|v| v.as_str());

        let tools = self.manager.list_tools(server_filter).await;

        let filtered: Vec<serde_json::Value> = tools
            .iter()
            .filter(|t| {
                if let Some(q) = &query {
                    let name_match = t.namespaced_name.to_lowercase().contains(q);
                    let server_match = t.server.to_lowercase().contains(q);
                    let desc_match = t.description.to_lowercase().contains(q);
                    if !(name_match || server_match || desc_match) {
                        return false;
                    }
                }
                true
            })
            .map(|t| {
                json!({
                    "namespaced_name": t.namespaced_name,
                    "server": t.server,
                    "description": t.description
                })
            })
            .collect();

        let count = filtered.len();
        let result = json!({
            "tools": filtered,
            "count": count,
            "note": "Use load_skill to inspect full JSON schemas and mcp_call_tool to execute."
        });

        ToolOutput::success(result.to_string())
    }
}
