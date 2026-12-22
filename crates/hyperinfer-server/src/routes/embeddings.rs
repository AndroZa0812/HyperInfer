//! OpenAI-compatible `POST /v1/embeddings` proxy handler.
//!
//! Validates the request, authenticates the virtual key, resolves and
//! authorizes the model, enforces quotas, selects a deployment, forwards to
//! the upstream provider, and records telemetry, usage and cost.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hyperinfer_core::{
    ConfigStore, CostCalculator, Database, EmbeddingRequest, EmbeddingResponse, EncodingFormat,
    WeightedUsage,
};

use crate::proxy::{self, ProxyError};
use crate::state::AppState;

fn api_error(
    status: StatusCode,
    message: impl Into<String>,
    kind: &str,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        status,
        Json(serde_json::json!({
            "error": {
                "message": message.into(),
                "type": kind,
                "code": status.as_u16(),
            }
        })),
    )
}

fn map_proxy_error(e: ProxyError) -> (StatusCode, Json<serde_json::Value>) {
    api_error(
        StatusCode::from_u16(e.code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        e.error,
        "proxy_error",
    )
}

/// Convert an internal embedding response into the OpenAI wire shape,
/// optionally base64-encoding the float vectors.
pub fn embedding_response_to_json(
    resp: &EmbeddingResponse,
    format: EncodingFormat,
) -> serde_json::Value {
    let data: Vec<serde_json::Value> = resp
        .data
        .iter()
        .map(|item| {
            let embedding = match format {
                EncodingFormat::Float => serde_json::json!(item.embedding),
                EncodingFormat::Base64 => {
                    let bytes: Vec<u8> = item
                        .embedding
                        .iter()
                        .flat_map(|v| v.to_le_bytes())
                        .collect();
                    serde_json::json!(STANDARD.encode(bytes))
                }
            };
            serde_json::json!({
                "object": "embedding",
                "index": item.index,
                "embedding": embedding,
            })
        })
        .collect();

    serde_json::json!({
        "object": "list",
        "data": data,
        "model": resp.model,
        "usage": {
            "prompt_tokens": resp.usage.prompt_tokens,
            "total_tokens": resp.usage.total_tokens,
        }
    })
}

/// OpenAI-compatible embeddings endpoint.
pub async fn embeddings_handler<D, C>(
    State(state): State<AppState<D, C>>,
    headers: axum::http::HeaderMap,
    Json(request): Json<EmbeddingRequest>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)>
where
    D: Database + Clone + Send + Sync + 'static,
    C: ConfigStore,
{
    let start = Instant::now();

    // 1. Validate the request.
    if let Err(e) = request.validate() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            e.to_string(),
            "invalid_request_error",
        ));
    }

    // 2. Estimate tokens for quota accounting.
    let estimated_tokens = request.input.estimated_tokens();

    // 3. Authenticate the virtual key.
    let auth = proxy::authenticate_api_key(&state.db, &headers)
        .await
        .map_err(map_proxy_error)?;

    // 4. Resolve and authorize model access.
    let resolved = proxy::resolve_and_authorize_model(&state.db, &request.model, &auth)
        .await
        .map_err(|(code, message)| {
            api_error(
                StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                message,
                "invalid_request_error",
            )
        })?;

    // 5. Enforce team and key RPM/TPM limits.
    let team_tpm_limit = proxy::check_quotas(&state, &auth, estimated_tokens)
        .await
        .map_err(map_proxy_error)?;

    // 6. Load active deployments for the resolved target model.
    let mut deployments = state
        .db
        .list_deployments(&resolved.target_model, Some(true))
        .await
        .map_err(|e| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to load deployments: {}", e),
                "internal_error",
            )
        })?;

    if !resolved.deployment_ids.is_empty() {
        deployments.retain(|d| resolved.deployment_ids.contains(&d.id));
    }
    if let Some(ref provider) = resolved.provider {
        deployments.retain(|d| d.provider.eq_ignore_ascii_case(provider));
    }
    if deployments.is_empty() {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            format!(
                "No active deployments found for model '{}'",
                resolved.target_model
            ),
            "not_found_error",
        ));
    }

    // 7. Select a deployment using the shared router engine.
    let proxy_router = match &state.proxy_router {
        Some(r) => Arc::clone(r),
        None => Arc::new(proxy::ProxyRouter::new_in_memory().await),
    };
    let model_aliases = state.config.read().await.model_aliases.clone();
    let selected = proxy::select_deployment_for_model(
        &state.db,
        &request.model,
        &deployments,
        &model_aliases,
        Some(&auth),
    )
    .await
    .map_err(|e| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Routing failed: {}", e),
            "routing_error",
        )
    })?;

    let deployment_id = selected.deployment.id.clone();

    // 8. Forward to the upstream provider.
    let mut upstream_request = request.clone();
    upstream_request.model = resolved.target_model.clone();

    let response = match proxy::forward_embed(
        proxy_router.providers(),
        &upstream_request,
        &selected.base_url,
        &selected.api_key,
        &selected.provider,
        proxy_router.allows_localhost(),
        &selected.headers,
    )
    .await
    {
        Ok(response) => response,
        Err(code) => {
            if code == 429 {
                proxy_router.record_quota_exhausted(&deployment_id).await;
            } else {
                proxy_router.record_failure(&deployment_id).await;
            }
            return Err(api_error(
                StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                "Upstream embeddings request failed",
                "upstream_error",
            ));
        }
    };

    let elapsed_ms = start.elapsed().as_millis() as i64;
    let prompt_tokens = response.usage.prompt_tokens;

    // 9. Record telemetry span attributes.
    let proxy_span = tracing::info_span!(
        "hyperinfer.proxy.embeddings",
        otel.name = "hyperinfer.proxy.embeddings"
    );
    crate::telemetry::record_proxy_span_attributes(
        &proxy_span,
        &crate::telemetry::ProxySpanAttributes {
            provider: &selected.provider.to_string(),
            request_model: &request.model,
            response_model: Some(&response.model),
            operation: "embeddings",
            team_id: &auth.team_id,
            api_key_id: &auth.api_key_id,
            deployment_id: &deployment_id,
            is_fallback: false,
            input_tokens: prompt_tokens,
            output_tokens: 0,
            response_id: Some(&response.id),
            finish_reason: None,
            input_preview: None,
            output_preview: None,
        },
        state.plugins.redaction().as_deref(),
    );

    // 10. Record routing success.
    proxy_router
        .record_success(&deployment_id, elapsed_ms as f64, prompt_tokens as u64)
        .await;

    // 11. Reconcile team TPM with the actual prompt tokens.
    if let (Some(ref limiter), Some(tpm_limit)) = (&state.rate_limiter, team_tpm_limit) {
        if (prompt_tokens as u64) > estimated_tokens {
            if let Err(e) = limiter
                .check_tpm(
                    &auth.team_id,
                    tpm_limit,
                    prompt_tokens as u64 - estimated_tokens,
                )
                .await
            {
                tracing::warn!(team_id = %auth.team_id, error = %e, "Post-response TPM accounting failed");
            }
        }
    }

    // 12. Record usage in the database.
    if let Err(e) = state
        .db
        .record_usage(
            &auth.team_id,
            &auth.api_key_id,
            &resolved.target_model,
            prompt_tokens as i32,
            0,
            elapsed_ms,
        )
        .await
    {
        tracing::warn!(error = ?e, "Failed to record embeddings usage log");
    }

    // 13. Charge weighted cost to the API key.
    let cost_cents = CostCalculator::with_defaults().calculate_cost_cents_ceil(
        &resolved.target_model,
        &WeightedUsage {
            input_tokens: prompt_tokens as u64,
            cached_input_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
        },
    );
    if cost_cents > 0 {
        let api_key_id = auth.api_key_id.clone();
        if let Err(e) = state.db.record_api_key_spend(&api_key_id, cost_cents).await {
            tracing::warn!(
                api_key_id = %api_key_id,
                cost_cents,
                error = ?e,
                "Failed to record embeddings API key spend"
            );
        }
    }

    // 14. Return the OpenAI-compatible response.
    let format = request.encoding_format.unwrap_or_default();
    Ok(Json(embedding_response_to_json(&response, format)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperinfer_core::{EmbeddingData, EmbeddingUsage};

    fn make_response(embeddings: Vec<Vec<f32>>) -> EmbeddingResponse {
        EmbeddingResponse {
            id: "emb-123".to_string(),
            object: "list".to_string(),
            model: "text-embedding-ada-002".to_string(),
            data: embeddings
                .into_iter()
                .enumerate()
                .map(|(i, embedding)| EmbeddingData {
                    index: i as u32,
                    embedding,
                    object: "embedding".to_string(),
                })
                .collect(),
            usage: EmbeddingUsage {
                prompt_tokens: 10,
                total_tokens: 10,
            },
        }
    }

    #[test]
    fn test_embedding_response_to_json_float() {
        let resp = make_response(vec![vec![0.5, 0.25, 0.75]]);
        let json = embedding_response_to_json(&resp, EncodingFormat::Float);

        assert_eq!(json["object"], "list");
        assert_eq!(json["model"], "text-embedding-ada-002");
        assert_eq!(json["usage"]["prompt_tokens"], 10);
        assert_eq!(json["usage"]["total_tokens"], 10);
        assert_eq!(json["data"][0]["object"], "embedding");
        assert_eq!(json["data"][0]["index"], 0);
        assert_eq!(json["data"][0]["embedding"][0], 0.5);
        assert_eq!(json["data"][0]["embedding"][1], 0.25);
        assert_eq!(json["data"][0]["embedding"][2], 0.75);
    }

    #[test]
    fn test_embedding_response_to_json_base64() {
        let resp = make_response(vec![vec![1.0, 2.0, 3.0]]);
        let json = embedding_response_to_json(&resp, EncodingFormat::Base64);

        let encoded = json["data"][0]["embedding"].as_str().unwrap();
        let decoded = STANDARD.decode(encoded).unwrap();
        assert_eq!(decoded.len(), 12);

        let values: Vec<f32> = decoded
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(values, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn test_api_error_shape() {
        let (status, body) = api_error(
            StatusCode::BAD_REQUEST,
            "test message",
            "invalid_request_error",
        );
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.0["error"]["message"], "test message");
        assert_eq!(body.0["error"]["type"], "invalid_request_error");
        assert_eq!(body.0["error"]["code"], 400);
    }

    #[test]
    fn test_map_proxy_error_preserves_status() {
        let (status, body) = map_proxy_error(ProxyError {
            error: "auth failed".to_string(),
            code: 401,
        });
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body.0["error"]["message"], "auth failed");
    }
}
