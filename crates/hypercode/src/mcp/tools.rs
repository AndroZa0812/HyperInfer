//! MCP tool info types and result parsing.

use serde::{Deserialize, Serialize};

/// Deserialized info about a single MCP tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpToolInfo {
    pub server: String,
    pub name: String,
    pub namespaced_name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Parse the result of a `tools/list` call into tool info structs.
pub fn parse_tools_result(
    server: &str,
    result: &serde_json::Value,
) -> Result<Vec<McpToolInfo>, String> {
    let tools = result
        .get("tools")
        .ok_or("Missing 'tools' in result")?
        .as_array()
        .ok_or("'tools' is not an array")?;

    let mut infos = Vec::new();
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or("Tool missing 'name'")?
            .to_string();
        let description = tool
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("")
            .to_string();
        let input_schema = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));

        infos.push(McpToolInfo {
            server: server.to_string(),
            name: name.clone(),
            namespaced_name: format!("{}__{}", server, name),
            description,
            input_schema,
        });
    }
    Ok(infos)
}

/// Format the result of a `tools/call` into a human-readable string.
pub fn format_call_result(result: &serde_json::Value) -> Result<String, String> {
    if result.get("isError").and_then(|v| v.as_bool()) == Some(true) {
        let msg = result
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Tool call failed");
        return Err(msg.to_string());
    }

    let content = result
        .get("content")
        .ok_or("Missing 'content' in result")?
        .as_array()
        .ok_or("'content' is not an array")?;

    let mut texts = Vec::new();
    for item in content {
        if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
            texts.push(text.to_string());
        }
    }

    if !texts.is_empty() {
        Ok(texts.join("\n"))
    } else {
        Ok(serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string()))
    }
}
