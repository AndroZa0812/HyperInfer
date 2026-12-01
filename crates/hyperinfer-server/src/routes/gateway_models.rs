//! Admin CRUD endpoints for Gateway Models and Access Grants.

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};

use hyperinfer_core::{
    ConfigStore, CreateGatewayModelRequest, Database, DbError, GatewayModel, GrantInput,
    ModelAccessGrant, UpdateGatewayModelRequest,
};

use crate::{
    auth::{AuthClaims, RequireAdmin},
    state::AppState,
};

/// Response DTO for gateway model endpoints.
#[derive(serde::Serialize)]
pub struct GatewayModelResponse {
    #[serde(flatten)]
    pub model: GatewayModel,
    pub grants: Vec<ModelAccessGrant>,
    pub matching_deployments: usize,
    pub active_deployments: usize,
}

fn default_visibility() -> String {
    "public".to_string()
}

fn default_true() -> bool {
    true
}

/// Request DTO for creating a gateway model with optional grants.
#[derive(serde::Deserialize)]
pub struct AdminCreateGatewayModelRequest {
    pub name: String,
    pub display_name: Option<String>,
    pub target_model: String,
    pub provider: String,
    #[serde(default = "default_visibility")]
    pub visibility: String,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(default)]
    pub deployment_ids: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub grants: Vec<GrantInput>,
}

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

/// Request DTO for updating a gateway model with optional grants.
#[derive(serde::Deserialize)]
pub struct AdminUpdateGatewayModelRequest {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub display_name: Option<Option<String>>,
    pub target_model: Option<String>,
    pub provider: Option<String>,
    pub visibility: Option<String>,
    pub is_active: Option<bool>,
    pub deployment_ids: Option<Vec<String>>,
    pub aliases: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub description: Option<Option<String>>,
    pub grants: Option<Vec<GrantInput>>,
}

/// Request DTO for setting all grants on a model.
#[derive(serde::Deserialize)]
pub struct SetGrantsRequest {
    pub grants: Vec<GrantInput>,
}

/// Request DTO for adding a single grant.
#[derive(serde::Deserialize)]
pub struct AddGrantRequest {
    pub principal_type: String,
    pub principal_id: String,
}

/// Build a GatewayModelResponse from a model and its grants.
async fn build_response<D: Database>(db: &D, model: GatewayModel) -> GatewayModelResponse {
    let grants = db
        .list_model_access_grants(&model.id)
        .await
        .unwrap_or_default();
    let all_deployments = db.list_deployments("", None).await.unwrap_or_default();
    let matching = all_deployments
        .iter()
        .filter(|d| {
            d.model == model.target_model && d.provider.eq_ignore_ascii_case(&model.provider)
        })
        .count();
    let active = all_deployments
        .iter()
        .filter(|d| {
            d.model == model.target_model
                && d.provider.eq_ignore_ascii_case(&model.provider)
                && d.is_active
        })
        .count();

    GatewayModelResponse {
        model,
        grants,
        matching_deployments: matching,
        active_deployments: active,
    }
}

/// GET /v1/admin/models - List all gateway models.
pub async fn list_gateway_models(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
) -> Result<Json<Vec<GatewayModelResponse>>, (StatusCode, String)> {
    let models = state
        .db
        .list_gateway_models()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut responses = Vec::new();
    for model in models {
        responses.push(build_response(&state.db, model).await);
    }

    Ok(Json(responses))
}

/// POST /v1/admin/models - Create a new gateway model.
pub async fn create_gateway_model(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Json(req): Json<AdminCreateGatewayModelRequest>,
) -> Result<(StatusCode, Json<GatewayModelResponse>), (StatusCode, String)> {
    if req.name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "name is required".to_string()));
    }
    if req.target_model.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "target_model is required".to_string(),
        ));
    }
    if req.provider.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "provider is required".to_string()));
    }

    let create_req = CreateGatewayModelRequest {
        name: req.name,
        display_name: req.display_name,
        target_model: req.target_model,
        provider: req.provider,
        visibility: req.visibility,
        is_active: req.is_active,
        deployment_ids: req.deployment_ids,
        aliases: req.aliases,
        description: req.description,
    };

    let model = state
        .db
        .create_gateway_model(create_req)
        .await
        .map_err(|e| match e {
            DbError::UniqueViolation(_) => (
                StatusCode::CONFLICT,
                "Model name already exists".to_string(),
            ),
            DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        })?;

    // Set grants if provided
    if !req.grants.is_empty() {
        state
            .db
            .set_model_access_grants(&model.id, req.grants)
            .await
            .map_err(|e| match e {
                DbError::NotFound => (StatusCode::NOT_FOUND, "Model not found".to_string()),
                DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg),
                other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
            })?;
    }

    let response = build_response(&state.db, model).await;
    Ok((StatusCode::CREATED, Json(response)))
}

/// GET /v1/admin/models/{id} - Get a specific gateway model.
pub async fn get_gateway_model(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> Result<Json<GatewayModelResponse>, (StatusCode, String)> {
    let model = state
        .db
        .get_gateway_model(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Model not found".to_string()))?;

    Ok(Json(build_response(&state.db, model).await))
}

/// PUT /v1/admin/models/{id} - Update a gateway model.
pub async fn update_gateway_model(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
    Json(req): Json<AdminUpdateGatewayModelRequest>,
) -> Result<Json<GatewayModelResponse>, (StatusCode, String)> {
    let update_req = UpdateGatewayModelRequest {
        name: req.name,
        display_name: req.display_name,
        target_model: req.target_model,
        provider: req.provider,
        visibility: req.visibility,
        is_active: req.is_active,
        deployment_ids: req.deployment_ids,
        aliases: req.aliases,
        description: req.description,
    };

    let model = state
        .db
        .update_gateway_model(&id, update_req)
        .await
        .map_err(|e| match e {
            DbError::NotFound => (StatusCode::NOT_FOUND, "Model not found".to_string()),
            DbError::UniqueViolation(_) => (
                StatusCode::CONFLICT,
                "Model name already exists".to_string(),
            ),
            DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg),
            other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })?;

    // Update grants if provided
    if let Some(grants) = req.grants {
        state
            .db
            .set_model_access_grants(&model.id, grants)
            .await
            .map_err(|e| match e {
                DbError::NotFound => (StatusCode::NOT_FOUND, "Model not found".to_string()),
                DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg),
                other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
            })?;
    }

    Ok(Json(build_response(&state.db, model).await))
}

/// DELETE /v1/admin/models/{id} - Delete a gateway model.
pub async fn delete_gateway_model(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    state
        .db
        .delete_gateway_model(&id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => (StatusCode::NOT_FOUND, "Model not found".to_string()),
            other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /v1/admin/models/{id}/grants - List grants for a model.
pub async fn list_model_grants(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> Result<Json<Vec<ModelAccessGrant>>, (StatusCode, String)> {
    // Verify model exists
    state
        .db
        .get_gateway_model(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Model not found".to_string()))?;

    let grants = state
        .db
        .list_model_access_grants(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(grants))
}

/// PUT /v1/admin/models/{id}/grants - Replace all grants for a model.
pub async fn set_model_grants(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
    Json(req): Json<SetGrantsRequest>,
) -> Result<Json<Vec<ModelAccessGrant>>, (StatusCode, String)> {
    // Verify model exists
    state
        .db
        .get_gateway_model(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Model not found".to_string()))?;

    let grants = state
        .db
        .set_model_access_grants(&id, req.grants)
        .await
        .map_err(|e| match e {
            DbError::NotFound => (StatusCode::NOT_FOUND, "Model not found".to_string()),
            DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg),
            other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })?;

    Ok(Json(grants))
}

/// POST /v1/admin/models/{id}/grants - Add a grant to a model.
pub async fn add_model_grant(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
    Json(req): Json<AddGrantRequest>,
) -> Result<(StatusCode, Json<ModelAccessGrant>), (StatusCode, String)> {
    // Verify model exists
    state
        .db
        .get_gateway_model(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Model not found".to_string()))?;

    let grant = state
        .db
        .add_model_access_grant(&id, &req.principal_type, &req.principal_id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => (StatusCode::NOT_FOUND, "Model not found".to_string()),
            DbError::UniqueViolation(_) => {
                (StatusCode::CONFLICT, "Grant already exists".to_string())
            }
            DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg),
            other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })?;

    Ok((StatusCode::CREATED, Json(grant)))
}

/// DELETE /v1/admin/models/{id}/grants/{grant_id} - Remove a grant.
pub async fn remove_model_grant(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    _admin: RequireAdmin,
    Path((id, grant_id)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    // Verify model exists
    state
        .db
        .get_gateway_model(&id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "Model not found".to_string()))?;

    state
        .db
        .remove_model_access_grant(&id, &grant_id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => (StatusCode::NOT_FOUND, "Grant not found".to_string()),
            other => (StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /v1/teams/{id}/models - List models accessible to a team.
pub async fn list_team_models(
    State(state): State<AppState<impl Database, impl ConfigStore>>,
    Extension(claims): Extension<AuthClaims>,
    Path(team_id): Path<String>,
) -> Result<Json<Vec<GatewayModel>>, (StatusCode, String)> {
    // Check access: admin or team member
    if claims.role != "admin" && claims.team_id != team_id {
        return Err((
            StatusCode::FORBIDDEN,
            "Not a member of this team".to_string(),
        ));
    }

    let models = state
        .db
        .list_gateway_models()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let grants = state
        .db
        .list_all_model_access_grants()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Filter to active models accessible to this team
    let accessible: Vec<_> = models
        .into_iter()
        .filter(|m| {
            if !m.is_active {
                return false;
            }
            if m.visibility == "public" {
                return true;
            }
            // Restricted: check for team grant
            grants.iter().any(|g| {
                g.model_id == m.id && g.principal_type == "team" && g.principal_id == team_id
            })
        })
        .collect();

    Ok(Json(accessible))
}

#[cfg(test)]
#[path = "gateway_models_tests.rs"]
mod tests;
