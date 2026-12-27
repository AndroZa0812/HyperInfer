//! Memory runtime: initializes the memory store and provides tool registration.

use std::collections::HashSet;

use super::embed::ClientEmbedder;
use super::remote::{derive_repo_id, MemoryApiClient, RemoteMemoryStore};
use super::sqlite::LocalSqliteMemoryStore;
use super::{default_memory_db_path, MemoryScope, MemoryStore};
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
        Self::init_with_remote(workspace_root, settings, client, None)
    }

    /// Initialize the memory runtime with optional remote gateway.
    ///
    /// When `settings.memory.remote_enabled` is `true` and `remote_gateway` is
    /// `Some((base_url, api_key))`, a composite store is built that routes
    /// operations between the local SQLite store and the remote API based on
    /// scope. If `repo_id` cannot be derived, repo-scope remote operations
    /// fall back to local while team-scope remote queries remain enabled.
    pub fn init_with_remote(
        workspace_root: &Path,
        settings: &HyperCodeSettings,
        client: Option<(Arc<HyperInferClient>, String)>,
        remote_gateway: Option<(String, String)>,
    ) -> Option<Self> {
        if !settings.memory.enabled {
            return None;
        }

        let db_path = default_memory_db_path(workspace_root);
        let local_store = match LocalSqliteMemoryStore::open(&db_path) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, path = %db_path.display(), "failed to open memory store");
                return None;
            }
        };

        let local_store = if let Some(model) = &settings.memory.embedding_model {
            if let Some((http_client, api_key)) = client {
                let embedder = ClientEmbedder::new(
                    http_client,
                    api_key,
                    model.clone(),
                    settings.memory.embedding_dimensions,
                    settings.memory.embedding_max_tokens,
                    None,
                );
                local_store.with_embedder(Arc::new(embedder))
            } else {
                tracing::warn!(model = %model, "embedding model configured but no client provided");
                local_store
            }
        } else {
            local_store
        };

        // Build composite store if remote is enabled and gateway is provided
        if settings.memory.remote_enabled {
            if let Some((base_url, api_key)) = remote_gateway {
                let repo_id = derive_repo_id(workspace_root, settings.memory.repo_id.as_deref());
                if repo_id.is_none() {
                    tracing::info!(
                        "repo remote routing disabled (no repo_id); team remote queries remain enabled"
                    );
                }

                let remote_scopes = parse_remote_scopes(&settings.memory.remote_scopes);
                let api = MemoryApiClient::new(&base_url, &api_key);
                let remote_store = RemoteMemoryStore::new(api, repo_id.clone());
                let composite = super::composite::CompositeMemoryStore::new(
                    Arc::new(local_store),
                    Arc::new(remote_store),
                    remote_scopes,
                    repo_id.is_some(),
                );

                return Some(Self {
                    store: Arc::new(composite),
                    write_approval: settings.memory.write_approval,
                });
            }
        }

        Some(Self {
            store: Arc::new(local_store),
            write_approval: settings.memory.write_approval,
        })
    }
}

/// Parse comma-separated remote scopes from settings string.
fn parse_remote_scopes(scopes_str: &str) -> HashSet<MemoryScope> {
    let mut scopes = HashSet::new();
    for part in scopes_str.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Ok(scope) = MemoryScope::parse_str(part) {
            scopes.insert(scope);
        }
    }
    scopes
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
