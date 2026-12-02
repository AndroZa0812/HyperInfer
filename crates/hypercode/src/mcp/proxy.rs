//! McpProxyTool: Proxy tool that wraps a single MCP tool for eager mode.

use crate::mcp::client::McpManager;
use crate::mcp::tools::McpToolInfo;
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use std::sync::Arc;

pub struct McpProxyTool {
    info: McpToolInfo,
    manager: Arc<McpManager>,
}

impl McpProxyTool {
    pub fn new(info: McpToolInfo, manager: Arc<McpManager>) -> Self {
        Self { info, manager }
    }
}

#[async_trait]
impl Tool for McpProxyTool {
    #[allow(clippy::misnamed_getters)]
    fn name(&self) -> &str {
        &self.info.namespaced_name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.info.namespaced_name.clone(),
            description: self.info.description.clone(),
            parameters: self.info.input_schema.clone(),
        }
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
        match self
            .manager
            .call_tool(&self.info.namespaced_name, args)
            .await
        {
            Ok(result) => ToolOutput::success(result),
            Err(e) => ToolOutput::error(e),
        }
    }
}
