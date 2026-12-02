//! load_skill: Load the full schema for a specific MCP tool or server.

use crate::mcp::client::McpManager;
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use serde_json::json;
use std::sync::Arc;

pub struct LoadSkillTool {
    manager: Arc<McpManager>,
}

impl LoadSkillTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for LoadSkillTool {
    fn name(&self) -> &str {
        "load_skill"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "load_skill".to_string(),
            description:
                "Load the full JSON schema for a specific MCP tool or all tools from a server."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Either a server name (e.g. 'github') or a namespaced tool name (e.g. 'github__list_repos')."
                    }
                },
                "required": ["name"]
            }),
        }
    }

    fn requires_approval(&self) -> bool {
        false
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
        let name = match args.get("name").and_then(|v| v.as_str()) {
            Some(n) => n.to_string(),
            None => return ToolOutput::error("Missing required parameter: name"),
        };

        let tools = self.manager.list_tools(None).await;

        let matches: Vec<&crate::mcp::tools::McpToolInfo> = tools
            .iter()
            .filter(|t| t.namespaced_name == name || t.server == name)
            .collect();

        if matches.is_empty() {
            return ToolOutput::error(format!("No tool or server found matching '{}'", name));
        }

        self.manager.record_loaded_skill(name.clone()).await;

        let schemas: Vec<serde_json::Value> = matches
            .iter()
            .map(|t| {
                json!({
                    "namespaced_name": t.namespaced_name,
                    "server": t.server,
                    "description": t.description,
                    "input_schema": t.input_schema
                })
            })
            .collect();

        let result = json!({
            "skills": schemas,
            "count": schemas.len()
        });

        ToolOutput::success(result.to_string())
    }
}
