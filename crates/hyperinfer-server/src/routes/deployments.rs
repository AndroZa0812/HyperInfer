//! Deployment CRUD routes.

use axum::{
    extract::{Json, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use hyperinfer_core::{ConfigStore, Database, DbError};
use serde::Deserialize;

use crate::auth::RequireAdmin;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct ListDeploymentsQuery {
    #[serde(default)]
    pub model: String,
    pub is_active: Option<bool>,
}

pub async fn list_deployments<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Query(query): Query<ListDeploymentsQuery>,
) -> impl IntoResponse {
    match state
        .db
        .list_deployments(&query.model, query.is_active)
        .await
    {
        Ok(deployments) => Json(deployments).into_response(),
        Err(e) => match e {
            DbError::InvalidUuid => (StatusCode::BAD_REQUEST, "Invalid UUID").into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to list deployments",
            )
                .into_response(),
        },
    }
}

pub async fn get_deployment<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.get_deployment(&id).await {
        Ok(Some(deployment)) => Json(deployment).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Deployment not found").into_response(),
        Err(e) => match e {
            DbError::InvalidUuid => (StatusCode::BAD_REQUEST, "Invalid UUID").into_response(),
            DbError::NotFound => (StatusCode::NOT_FOUND, "Deployment not found").into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to get deployment",
            )
                .into_response(),
        },
    }
}

fn provider_instance_load_error(e: DbError) -> (StatusCode, String) {
    // SqlxDb returns InvalidUuid for non-UUID ids while InMemoryDb returns
    // Ok(None); bad client input is a 400, not a 500.
    match e {
        DbError::InvalidUuid => (
            StatusCode::BAD_REQUEST,
            "Invalid provider instance id".to_string(),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to load provider instance".to_string(),
        ),
    }
}

/// When a deployment references a saved provider instance, the instance
/// is the single source of truth for base_url + secret: the deployment
/// stores only `provider-instance:<id>` and the proxy resolves it (with
/// headers) at request time.
async fn apply_provider_instance<D: Database>(
    db: &D,
    req: &mut hyperinfer_core::CreateDeploymentRequest,
) -> Result<(), (StatusCode, String)> {
    let Some(instance_id) = req.provider_instance_id.clone() else {
        return Ok(());
    };
    let instance = db
        .get_provider_instance(&instance_id)
        .await
        .map_err(provider_instance_load_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "provider instance not found".to_string(),
            )
        })?;
    if !instance.is_active {
        return Err((
            StatusCode::BAD_REQUEST,
            "provider instance is inactive".to_string(),
        ));
    }
    req.base_url = instance.base_url.clone();
    req.api_key_ref = Some(format!("provider-instance:{}", instance.id));
    if req.provider.trim().is_empty() {
        req.provider = instance
            .preset_id
            .clone()
            .unwrap_or_else(|| instance.name.clone());
    }
    Ok(())
}

pub async fn create_deployment<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Json(mut req): Json<hyperinfer_core::CreateDeploymentRequest>,
) -> impl IntoResponse {
    if let Err(msg) = req.validate() {
        return (StatusCode::BAD_REQUEST, msg).into_response();
    }
    if let Err((code, msg)) = apply_provider_instance(&state.db, &mut req).await {
        return (code, msg).into_response();
    }
    match state.db.create_deployment(req).await {
        Ok(deployment) => (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": deployment.id,
                "name": deployment.name,
                "provider": deployment.provider,
                "model": deployment.model,
                "base_url": deployment.base_url,
                "is_active": deployment.is_active,
                "weight": deployment.weight,
                "priority": deployment.priority,
                "max_tpm": deployment.max_tpm,
                "max_rpm": deployment.max_rpm,
                "cost_per_1k_input_tokens": deployment.cost_per_1k_input_tokens,
                "cost_per_1k_output_tokens": deployment.cost_per_1k_output_tokens,
                "metadata": deployment.metadata,
                "sort_order": deployment.sort_order,
                "created_at": deployment.created_at,
                "updated_at": deployment.updated_at,
            })),
        )
            .into_response(),
        Err(e) => match e {
            DbError::UniqueViolation(msg) => (StatusCode::CONFLICT, msg).into_response(),
            DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create deployment",
            )
                .into_response(),
        },
    }
}

pub async fn update_deployment<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
    Json(mut req): Json<hyperinfer_core::CreateDeploymentRequest>,
) -> impl IntoResponse {
    if let Err(msg) = req.validate() {
        return (StatusCode::BAD_REQUEST, msg).into_response();
    }
    if let Err((code, msg)) = apply_provider_instance(&state.db, &mut req).await {
        return (code, msg).into_response();
    }
    match state.db.update_deployment(&id, req).await {
        Ok(deployment) => Json(deployment).into_response(),
        Err(e) => match e {
            DbError::InvalidUuid => (StatusCode::BAD_REQUEST, "Invalid UUID").into_response(),
            DbError::NotFound => (StatusCode::NOT_FOUND, "Deployment not found").into_response(),
            DbError::UniqueViolation(msg) => (StatusCode::CONFLICT, msg).into_response(),
            DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update deployment",
            )
                .into_response(),
        },
    }
}

pub async fn delete_deployment<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_deployment(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => match e {
            DbError::InvalidUuid => (StatusCode::BAD_REQUEST, "Invalid UUID").into_response(),
            DbError::NotFound => (StatusCode::NOT_FOUND, "Deployment not found").into_response(),
            _ => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete deployment",
            )
                .into_response(),
        },
    }
}

// ── OpenAI-Compatible Proxy Handler ────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standalone::InMemoryDb;
    use hyperinfer_core::CreateProviderInstanceRequest;

    fn deployment_req(
        provider_instance_id: Option<String>,
    ) -> hyperinfer_core::CreateDeploymentRequest {
        hyperinfer_core::CreateDeploymentRequest {
            name: "dep".to_string(),
            provider: String::new(),
            model: "glm-5.3".to_string(),
            api_key_ref: Some("stale-literal".to_string()),
            provider_instance_id,
            base_url: "https://stale.example.com".to_string(),
            is_active: true,
            weight: 1,
            priority: 0,
            max_tpm: None,
            max_rpm: None,
            cost_per_1k_input_tokens: None,
            cost_per_1k_output_tokens: None,
            metadata: None,
            sort_order: None,
        }
    }

    #[tokio::test]
    async fn test_apply_provider_instance_rewrites_ref_and_base() {
        let db = InMemoryDb::new();
        let instance = db
            .create_provider_instance(CreateProviderInstanceRequest {
                name: "go".to_string(),
                preset_id: Some("opencode-go".to_string()),
                kind: Some("gateway".to_string()),
                base_url: Some("https://opencode.ai/inference/go/openai".to_string()),
                api_key_ref: Some("oc_sk-secret".to_string()),
                headers: None,
                is_active: true,
            })
            .await
            .unwrap();

        let mut req = deployment_req(Some(instance.id.clone()));
        apply_provider_instance(&db, &mut req).await.unwrap();
        assert_eq!(req.base_url, "https://opencode.ai/inference/go/openai");
        assert_eq!(
            req.api_key_ref.as_deref(),
            Some(format!("provider-instance:{}", instance.id).as_str())
        );
        assert_eq!(req.provider, "opencode-go");

        // Unknown instance -> 404; inactive -> 400.
        let mut req = deployment_req(Some("missing-id".to_string()));
        let err = apply_provider_instance(&db, &mut req).await.unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        db.update_provider_instance(
            &instance.id,
            hyperinfer_core::UpdateProviderInstanceRequest {
                is_active: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut req = deployment_req(Some(instance.id.clone()));
        let err = apply_provider_instance(&db, &mut req).await.unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn test_provider_instance_load_error_maps_invalid_uuid_to_400() {
        // SqlxDb::get_provider_instance returns DbError::InvalidUuid for
        // non-UUID ids (InMemoryDb returns Ok(None)); bad client input must
        // not surface as a 500.
        let (code, _) = provider_instance_load_error(DbError::InvalidUuid);
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let (code, _) = provider_instance_load_error(DbError::NotFound);
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn test_create_deployment_request_deserializes_without_provider_or_base_url() {
        let db = InMemoryDb::new();
        let instance = db
            .create_provider_instance(CreateProviderInstanceRequest {
                name: "go".to_string(),
                preset_id: Some("opencode-go".to_string()),
                kind: Some("gateway".to_string()),
                base_url: Some("https://opencode.ai/inference/go/openai".to_string()),
                api_key_ref: Some("oc_sk-secret".to_string()),
                headers: None,
                is_active: true,
            })
            .await
            .unwrap();

        // REST callers referencing a saved instance may omit provider and
        // base_url entirely; apply_provider_instance fills both.
        let mut req: hyperinfer_core::CreateDeploymentRequest =
            serde_json::from_value(serde_json::json!({
                "name": "dep",
                "model": "glm-5.3",
                "provider_instance_id": instance.id,
            }))
            .expect("provider/base_url must be optional when provider_instance_id is given");
        apply_provider_instance(&db, &mut req).await.unwrap();
        assert_eq!(req.base_url, "https://opencode.ai/inference/go/openai");
        assert_eq!(req.provider, "opencode-go");
    }
}
