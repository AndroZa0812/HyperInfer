//! Memory runtime: initializes the memory store and provides tool registration.

use super::embed::ClientEmbedder;
use super::sqlite::LocalSqliteMemoryStore;
use super::{default_memory_db_path, MemoryStore};
use crate::config::HyperCodeSettings;
use crate::tool::ToolRegistry;
use crate::tools::memory::{MemorySaveTool, MemorySearchTool};
use hyperinfer_client::HyperInferClient;
use std::path::Path;
use std::sync::Arc;

/// Runtime state for the memory subsystem.
pub struct MemoryRuntime {
    pub store: Arc<dyn MemoryStore>,
    pub write_approval: bool,
}

impl MemoryRuntime {
    /// Initialize the memory runtime from settings.
    ///
    /// Returns `None` if memory is disabled or initialization fails.
    pub fn init(
        workspace_root: &Path,
        settings: &HyperCodeSettings,
        client: Option<(Arc<HyperInferClient>, String)>,
    ) -> Option<Self> {
        if !settings.memory.enabled {
            return None;
        }

        let db_path = default_memory_db_path(workspace_root);
        let store = match LocalSqliteMemoryStore::open(&db_path) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, path = %db_path.display(), "failed to open memory store");
                return None;
            }
        };

        let store = if let Some(model) = &settings.memory.embedding_model {
            if let Some((http_client, api_key)) = client {
                let embedder = ClientEmbedder::new(
                    http_client,
                    api_key,
                    model.clone(),
                    settings.memory.embedding_dimensions,
                    settings.memory.embedding_max_tokens,
                    None,
                );
                store.with_embedder(Arc::new(embedder))
            } else {
                tracing::warn!(model = %model, "embedding model configured but no client provided");
                store
            }
        } else {
            store
        };

        Some(Self {
            store: Arc::new(store),
            write_approval: settings.memory.write_approval,
        })
    }
}

/// Register memory tools into the tool registry.
pub fn register_memory_tools(
    registry: &mut ToolRegistry,
    store: Arc<dyn MemoryStore>,
    write_approval: bool,
) {
    registry.register(MemorySearchTool::new(store.clone()));
    registry.register(MemorySaveTool::new(store, write_approval));
}
