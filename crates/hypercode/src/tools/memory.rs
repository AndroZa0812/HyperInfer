//! Memory tools: `memory_search` and `memory_save`.

use crate::memory::{MemoryDraft, MemoryScope, MemoryStore};
use crate::tool::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use hyperinfer_core::ToolDefinition;
use serde::Deserialize;
use std::sync::Arc;

/// Tool that searches the agent's persistent memory store.
pub struct MemorySearchTool {
    store: Arc<dyn MemoryStore>,
}

impl MemorySearchTool {
    pub fn new(store: Arc<dyn MemoryStore>) -> Self {
        Self { store }
    }
}

#[derive(Deserialize)]
struct MemorySearchArgs {
    query: String,
    scope: Option<String>,
    limit: Option<u32>,
}

#[async_trait]
impl Tool for MemorySearchTool {
    fn name(&self) -> &str {
        "memory_search"
    }

    fn requires_approval(&self) -> bool {
        false
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory_search".to_string(),
            description: "Search the agent's persistent memory for relevant facts, decisions, and context. Use this to recall prior learnings about the codebase, user preferences, or project conventions.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query text."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["user", "repo", "team"],
                        "description": "Optional scope to search within."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 25,
                        "description": "Maximum number of results (default 8)."
                    }
                },
                "required": ["query"]
            }),
        }
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
        let parsed: MemorySearchArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => {
                return ToolOutput::error(format!("Invalid arguments for memory_search: {}", e))
            }
        };

        if parsed.query.trim().is_empty() {
            return ToolOutput::error("Query must not be empty.");
        }

        let scope = match parsed.scope.as_deref() {
            None => None,
            Some(s) => match MemoryScope::parse_str(s) {
                Ok(sc) => Some(sc),
                Err(e) => return ToolOutput::error(format!("Invalid scope: {}", e)),
            },
        };

        let limit = parsed.limit.unwrap_or(8).clamp(1, 25) as usize;

        match self.store.search(&parsed.query, scope, limit).await {
            Ok(hits) if hits.is_empty() => {
                ToolOutput::success(format!("No memories found matching '{}'.", parsed.query))
            }
            Ok(hits) => {
                let mut out = format!(
                    "Found {} memory(ies) matching '{}':\n\n",
                    hits.len(),
                    parsed.query
                );
                for (i, hit) in hits.iter().enumerate() {
                    let id_prefix = &hit.record.id[..8.min(hit.record.id.len())];
                    let tags = if hit.record.tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [tags: {}]", hit.record.tags.join(", "))
                    };
                    let snippet = match &hit.snippet {
                        Some(s) if !s.is_empty() => format!("\n  Snippet: {}", s),
                        _ => String::new(),
                    };
                    out.push_str(&format!(
                        "{}. [{}] scope={} score={:.3}{}\n   {}\n   Created: {}{}\n",
                        i + 1,
                        id_prefix,
                        hit.record.scope,
                        hit.score,
                        tags,
                        truncate(&hit.record.content, 200),
                        hit.record.created_at.format("%Y-%m-%d %H:%M"),
                        snippet
                    ));
                }
                ToolOutput::success(out)
            }
            Err(e) => ToolOutput::error(format!("Memory search failed: {}", e)),
        }
    }
}

/// Tool that saves a new memory to the agent's persistent memory store.
pub struct MemorySaveTool {
    store: Arc<dyn MemoryStore>,
    write_approval: bool,
}

impl MemorySaveTool {
    pub fn new(store: Arc<dyn MemoryStore>, write_approval: bool) -> Self {
        Self {
            store,
            write_approval,
        }
    }
}

#[derive(Deserialize)]
struct MemorySaveArgs {
    content: String,
    scope: Option<String>,
    tags: Option<Vec<String>>,
    supersedes: Option<String>,
}

#[async_trait]
impl Tool for MemorySaveTool {
    fn name(&self) -> &str {
        "memory_save"
    }

    fn requires_approval(&self) -> bool {
        self.write_approval
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory_save".to_string(),
            description: "Save a new memory (fact, decision, or context) to the agent's persistent memory store. Use this to record important learnings, user preferences, or project conventions that should persist across sessions.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "description": "The memory content to save."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["user", "repo", "team"],
                        "description": "Scope of the memory (default: repo)."
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional tags for categorization."
                    },
                    "supersedes": {
                        "type": "string",
                        "description": "Optional ID or prefix of an existing memory to supersede."
                    }
                },
                "required": ["content"]
            }),
        }
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolOutput {
        let parsed: MemorySaveArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => {
                return ToolOutput::error(format!("Invalid arguments for memory_save: {}", e))
            }
        };

        if parsed.content.trim().is_empty() {
            return ToolOutput::error("Content must not be empty.");
        }

        let scope = match parsed.scope.as_deref() {
            None => MemoryScope::Repo,
            Some(s) => match MemoryScope::parse_str(s) {
                Ok(sc) => sc,
                Err(e) => return ToolOutput::error(format!("Invalid scope: {}", e)),
            },
        };

        let draft = MemoryDraft {
            content: parsed.content.trim().to_string(),
            scope,
            tags: parsed.tags.unwrap_or_default(),
            supersedes: parsed.supersedes,
        };

        match self.store.save(draft).await {
            Ok(record) => {
                let id_prefix = &record.id[..8.min(record.id.len())];
                ToolOutput::success(format!(
                    "Memory saved: [{}] scope={} status={}\nContent: {}",
                    id_prefix,
                    record.scope,
                    record.status,
                    truncate(&record.content, 100)
                ))
            }
            Err(e) => ToolOutput::error(format!("Failed to save memory: {}", e)),
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut cut = max;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}…", &s[..cut])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::LocalSqliteMemoryStore;

    #[tokio::test]
    async fn memory_search_tool_executes() {
        let store = LocalSqliteMemoryStore::in_memory().unwrap();
        let store_arc = Arc::new(store);

        // Save a memory first
        let draft = MemoryDraft {
            content: "The build system uses Cargo with workspace members.".to_string(),
            scope: MemoryScope::Repo,
            tags: vec!["build".to_string()],
            supersedes: None,
        };
        store_arc.save(draft).await.unwrap();

        let tool = MemorySearchTool::new(store_arc.clone());
        let args = serde_json::json!({ "query": "build system" });
        let output = tool.execute(args, &ToolContext::new("/tmp")).await;
        assert!(!output.is_error);
        assert!(output.content.contains("build"));
    }

    #[tokio::test]
    async fn memory_save_tool_executes() {
        let store = LocalSqliteMemoryStore::in_memory().unwrap();
        let store_arc = Arc::new(store);

        let tool = MemorySaveTool::new(store_arc.clone(), false);
        let args = serde_json::json!({
            "content": "User prefers Rust over Go for new services.",
            "scope": "user",
            "tags": ["preference", "language"]
        });
        let output = tool.execute(args, &ToolContext::new("/tmp")).await;
        assert!(!output.is_error);
        assert!(output.content.contains("Memory saved"));

        // Verify it was saved
        let hits = store_arc.search("Rust", None, 5).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].record.scope, MemoryScope::User);
    }

    #[test]
    fn memory_save_tool_requires_approval_respects_flag() {
        let store = LocalSqliteMemoryStore::in_memory().unwrap();
        let store_arc = Arc::new(store);

        let tool_no_approval = MemorySaveTool::new(store_arc.clone(), false);
        assert!(!tool_no_approval.requires_approval());

        let tool_with_approval = MemorySaveTool::new(store_arc.clone(), true);
        assert!(tool_with_approval.requires_approval());
    }

    #[test]
    fn memory_search_tool_never_requires_approval() {
        let store = LocalSqliteMemoryStore::in_memory().unwrap();
        let store_arc = Arc::new(store);
        let tool = MemorySearchTool::new(store_arc);
        assert!(!tool.requires_approval());
    }
}
