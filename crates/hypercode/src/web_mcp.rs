//! MCP management HTTP handlers for `hypercode web`.

use crate::mcp::{McpServerConfig, McpServerView, McpToolInfo};
use crate::web::WebState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Serialize)]
pub(crate) struct McpServersResponse {
    pub(crate) servers: Vec<McpServerView>,
    pub(crate) catalog_mode: bool,
    pub(crate) loaded_skills: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct McpServerActionResponse {
    pub(crate) server: McpServerView,
    pub(crate) tools: Vec<McpToolInfo>,
}

#[derive(Serialize)]
pub(crate) struct McpToolsResponse {
    pub(crate) tools: Vec<McpToolInfo>,
    pub(crate) catalog_mode: bool,
    pub(crate) loaded_skills: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct McpToolsQuery {
    pub(crate) server: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SetCatalogModeRequest {
    pub(crate) enabled: bool,
}

pub(crate) async fn list_mcp_servers_handler(
    State(state): State<Arc<WebState>>,
) -> Json<McpServersResponse> {
    let servers = state.mcp_manager.list_servers().await;
    let catalog_mode = state.mcp_manager.is_catalog_mode().await;
    let loaded_skills = state.mcp_manager.loaded_skills().await;
    Json(McpServersResponse {
        servers,
        catalog_mode,
        loaded_skills,
    })
}

pub(crate) async fn add_mcp_server_handler(
    State(state): State<Arc<WebState>>,
    Json(cfg): Json<McpServerConfig>,
) -> Result<Json<McpServerView>, (StatusCode, String)> {
    match state.mcp_manager.add_server(cfg.clone()).await {
        Ok(()) => {
            state.sync_all_session_mcp_tools().await;
            let servers = state.mcp_manager.list_servers().await;
            let view = servers
                .into_iter()
                .find(|s| s.name == cfg.name)
                .ok_or_else(|| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Server not found after add".to_string(),
                    )
                })?;
            Ok(Json(view))
        }
        Err(e) => Err((StatusCode::BAD_REQUEST, e)),
    }
}

pub(crate) async fn delete_mcp_server_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    match state.mcp_manager.remove_server(&name).await {
        Ok(true) => {
            state.sync_all_session_mcp_tools().await;
            Ok(Json(serde_json::json!({ "removed": true })))
        }
        Ok(false) => Err((
            StatusCode::NOT_FOUND,
            format!("Server '{}' not found", name),
        )),
        Err(e) => Err((StatusCode::NOT_FOUND, e)),
    }
}

pub(crate) async fn load_mcp_server_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<McpServerActionResponse>, (StatusCode, String)> {
    match state.mcp_manager.connect_server(&name).await {
        Ok(tools) => {
            state.sync_all_session_mcp_tools().await;
            let servers = state.mcp_manager.list_servers().await;
            let view = servers
                .into_iter()
                .find(|s| s.name == name)
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Server '{}' not found", name),
                    )
                })?;
            Ok(Json(McpServerActionResponse {
                server: view,
                tools,
            }))
        }
        Err(e) => Err((StatusCode::BAD_GATEWAY, e)),
    }
}

pub(crate) async fn unload_mcp_server_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<McpServerActionResponse>, (StatusCode, String)> {
    match state.mcp_manager.disconnect_server(&name).await {
        Ok(()) => {
            state.sync_all_session_mcp_tools().await;
            let servers = state.mcp_manager.list_servers().await;
            let view = servers
                .into_iter()
                .find(|s| s.name == name)
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Server '{}' not found", name),
                    )
                })?;
            let tools = state.mcp_manager.list_tools(Some(&name)).await;
            Ok(Json(McpServerActionResponse {
                server: view,
                tools,
            }))
        }
        Err(e) => Err((StatusCode::NOT_FOUND, e)),
    }
}

pub(crate) async fn reload_mcp_server_handler(
    State(state): State<Arc<WebState>>,
    Path(name): Path<String>,
) -> Result<Json<McpServerActionResponse>, (StatusCode, String)> {
    match state.mcp_manager.reload_server(&name).await {
        Ok(tools) => {
            state.sync_all_session_mcp_tools().await;
            let servers = state.mcp_manager.list_servers().await;
            let view = servers
                .into_iter()
                .find(|s| s.name == name)
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Server '{}' not found", name),
                    )
                })?;
            Ok(Json(McpServerActionResponse {
                server: view,
                tools,
            }))
        }
        Err(e) => Err((StatusCode::BAD_GATEWAY, e)),
    }
}

pub(crate) async fn set_mcp_catalog_mode_handler(
    State(state): State<Arc<WebState>>,
    Json(req): Json<SetCatalogModeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    match state.mcp_manager.set_catalog_mode(req.enabled).await {
        Ok(()) => {
            state.sync_all_session_mcp_tools().await;
            Ok(Json(serde_json::json!({ "catalog_mode": req.enabled })))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to set catalog mode: {}", e),
        )),
    }
}

pub(crate) async fn list_mcp_tools_handler(
    State(state): State<Arc<WebState>>,
    Query(query): Query<McpToolsQuery>,
) -> Json<McpToolsResponse> {
    let tools = state.mcp_manager.list_tools(query.server.as_deref()).await;
    let catalog_mode = state.mcp_manager.is_catalog_mode().await;
    let loaded_skills = state.mcp_manager.loaded_skills().await;
    Json(McpToolsResponse {
        tools,
        catalog_mode,
        loaded_skills,
    })
}

#[cfg(test)]
#[path = "web_mcp_tests.rs"]
mod tests;
