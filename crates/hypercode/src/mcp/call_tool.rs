//! mcp_call_tool: Call an MCP tool by its namespaced name.

use crate::mcp::client::McpManager;
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use serde_json::json;
use std::sync::Arc;

pub struct McpCallTool {
    manager: Arc<McpManager>,
}

impl McpCallTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for McpCallTool {
    fn name(&self) -> &str {
        "mcp_call_tool"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "mcp_call_tool".to_string(),
            description: "Call an MCP tool by its namespaced name (server__tool).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Namespaced tool name in the format 'server__tool'."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "Arguments to pass to the tool."
                    }
                },
                "required": ["name"]
            }),
        }
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
        let name = match args.get("name").and_then(|v| v.as_str()) {
            Some(n) => n.to_string(),
            None => return ToolOutput::error("Missing required parameter: name"),
        };

        let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));

        match self.manager.call_tool(&name, arguments).await {
            Ok(result) => ToolOutput::success(result),
            Err(e) => ToolOutput::error(e),
        }
    }
}
