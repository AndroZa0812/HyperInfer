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
    HyperInferError, WeightedUsage,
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
#[utoipa::path(
    post,
    path = "/v1/embeddings",
    request_body = EmbeddingRequest,
    responses(
        (status = 200, description = "Embeddings generated"),
        (status = 400, description = "Invalid request"),
        (status = 401, description = "Invalid API key"),
        (status = 404, description = "Model not found"),
        (status = 429, description = "Rate limit exceeded"),
        (status = 502, description = "Upstream provider error")
    ),
    tag = "embeddings"
)]
pub async fn embeddings_handler<D, C>(
    State(state): State<AppState<D, C>>,
    headers: axum::http::HeaderMap,
    Json(mut request): Json<EmbeddingRequest>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)>
where
    D: Database + Clone + Send + Sync + 'static,
    C: ConfigStore,
{
    let start = Instant::now();

    // 1. Authenticate the virtual key first, so unauthenticated callers cannot
    //    trigger tokenization work on large payloads.
    let auth = proxy::authenticate_api_key(&state.db, &headers)
        .await
        .map_err(map_proxy_error)?;

    // 2. Validate the request.
    if let Err(e) = request.validate() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            e.to_string(),
            "invalid_request_error",
        ));
    }

    // 3. Gateway-enforced truncation.
    if let Some(truncation) = request.truncation {
        let stats = hyperinfer_core::truncate_input(&mut request.input, truncation, &request.model)
            .await
            .map_err(|e| match e {
                HyperInferError::Config(ref io)
                    if io.kind() == std::io::ErrorKind::InvalidInput =>
                {
                    api_error(
                        StatusCode::BAD_REQUEST,
                        e.to_string(),
                        "invalid_request_error",
                    )
                }
                _ => api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    e.to_string(),
                    "internal_error",
                ),
            })?;
        if stats.truncated_inputs > 0 {
            tracing::debug!(
                truncated_inputs = stats.truncated_inputs,
                original_tokens = stats.original_tokens,
                kept_tokens = stats.kept_tokens,
                "Embedding input truncated"
            );
        }
    }

    // 4. Estimate tokens for quota accounting.
    let estimated_tokens = request.input.estimated_tokens();

    // 5. Resolve and authorize model access.
    let resolved = proxy::resolve_and_authorize_model(&state.db, &request.model, &auth)
        .await
        .map_err(|(code, message)| {
            api_error(
                StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                message,
                "invalid_request_error",
            )
        })?;

    // 6. Enforce team and key RPM/TPM limits.
    let team_tpm_limit = proxy::check_quotas(&state, &auth, estimated_tokens)
        .await
        .map_err(map_proxy_error)?;

    // 7. Load active deployments for the resolved target model.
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

    // 8. Select a deployment using the shared router engine.
    let proxy_router = match &state.proxy_router {
        Some(r) => Arc::clone(r),
        None => Arc::new(proxy::ProxyRouter::new_in_memory().await),
    };
    let model_aliases = state.config.read().await.model_aliases.clone();
    let selected = proxy::select_deployment_for_model(
        &state.db,
        &resolved.target_model,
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

    // 9. Forward to the upstream provider.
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

    // 10. Record telemetry span attributes.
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

    // 11. Record routing success.
    proxy_router
        .record_success(&deployment_id, elapsed_ms as f64, prompt_tokens as u64)
        .await;

    // 12. Reconcile team TPM with the actual prompt tokens.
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

    // 13. Record usage in the database.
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

    // 14. Charge weighted cost to the API key.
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

    // 15. Return the OpenAI-compatible response.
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
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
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

    #[test]
    fn test_openapi_includes_embeddings() {
        use utoipa::OpenApi as _;

        let doc = crate::routes::ApiDoc::openapi();
        let json = serde_json::to_value(&doc).unwrap();
        assert!(json["paths"]["/v1/embeddings"].is_object());
        assert!(json["components"]["schemas"]["EmbeddingRequest"].is_object());
        assert!(json["components"]["schemas"]["EmbeddingResponse"].is_object());
        assert!(json["components"]["schemas"]["Truncation"].is_object());
        assert!(json["components"]["schemas"]["TruncationMode"].is_object());
    }

    #[derive(Clone)]
    struct MockEmbedProvider {
        seen: std::sync::Arc<std::sync::Mutex<Vec<hyperinfer_core::EmbeddingInput>>>,
    }

    #[async_trait::async_trait]
    impl hyperinfer_providers::LlmProvider for MockEmbedProvider {
        fn name(&self) -> &str {
            "mock"
        }

        async fn chat(
            &self,
            _request: &hyperinfer_core::ChatRequest,
            _api_key: &str,
        ) -> Result<hyperinfer_core::ChatResponse, hyperinfer_core::HyperInferError> {
            Err(hyperinfer_core::HyperInferError::Unsupported(
                "chat not used in embeddings test".into(),
            ))
        }

        fn stream(
            &self,
            _request: &hyperinfer_core::ChatRequest,
            _api_key: &str,
        ) -> std::pin::Pin<
            Box<
                dyn futures::Stream<
                        Item = Result<hyperinfer_core::ChatChunk, hyperinfer_core::HyperInferError>,
                    > + Send
                    + 'static,
            >,
        > {
            Box::pin(futures::stream::empty())
        }

        async fn embed(
            &self,
            request: &EmbeddingRequest,
            _api_key: &str,
        ) -> Result<EmbeddingResponse, hyperinfer_core::HyperInferError> {
            self.seen.lock().unwrap().push(request.input.clone());
            let texts = request.input.texts();
            Ok(EmbeddingResponse {
                id: "mock-embed-1".to_string(),
                object: "list".to_string(),
                model: request.model.clone(),
                data: texts
                    .iter()
                    .enumerate()
                    .map(|(i, _)| EmbeddingData {
                        index: i as u32,
                        embedding: vec![0.5, 0.25],
                        object: "embedding".to_string(),
                    })
                    .collect(),
                usage: EmbeddingUsage {
                    prompt_tokens: 7,
                    total_tokens: 7,
                },
            })
        }
    }

    #[tokio::test]
    async fn test_embeddings_endpoint_end_to_end() {
        use crate::standalone::{InMemoryConfigStore, InMemoryDb};
        use crate::state::hash_key;
        use axum::body::Body;
        use axum::routing::post;
        use axum::Router;
        use hyperinfer_core::{Config, CreateDeploymentRequest, Database};
        use std::sync::Arc;
        use tokio::sync::RwLock;
        use tower::ServiceExt;

        let db = InMemoryDb::new();
        let team = db.create_team("Team", 10_000).await.unwrap();
        let user = db
            .create_user(&team.id, "user@test.local", "member", None)
            .await
            .unwrap();
        let raw_key = "test-virtual-key";
        db.create_api_key(&hash_key(raw_key), &user.id, &team.id, None)
            .await
            .unwrap();
        db.create_deployment(CreateDeploymentRequest {
            name: "mock-embed".to_string(),
            provider: "mock".to_string(),
            model: "test-embed".to_string(),
            api_key_ref: Some("upstream-key".to_string()),
            provider_instance_id: None,
            base_url: String::new(),
            is_active: true,
            weight: 1,
            priority: 0,
            max_tpm: None,
            max_rpm: None,
            cost_per_1k_input_tokens: None,
            cost_per_1k_output_tokens: None,
            metadata: None,
            sort_order: None,
        })
        .await
        .unwrap();

        // Public gateway model whose name differs from the deployment's model.
        db.create_gateway_model(hyperinfer_core::CreateGatewayModelRequest {
            name: "public-embed".to_string(),
            display_name: None,
            target_model: "test-embed".to_string(),
            provider: "mock".to_string(),
            visibility: "public".to_string(),
            is_active: true,
            deployment_ids: Vec::new(),
            aliases: Vec::new(),
            description: None,
        })
        .await
        .unwrap();

        let proxy_router = Arc::new(proxy::ProxyRouter::new_in_memory().await);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        proxy_router
            .providers()
            .register(MockEmbedProvider { seen: seen.clone() });

        let config = Arc::new(RwLock::new(Config {
            api_keys: std::collections::HashMap::new(),
            routing_rules: Vec::new(),
            quotas: std::collections::HashMap::new(),
            model_aliases: std::collections::HashMap::new(),
            default_provider: None,
        }));
        let state = AppState {
            config: config.clone(),
            db,
            config_manager: InMemoryConfigStore::new(config),
            admin_token: Arc::new("admin".to_string()),
            jwt_secret: Arc::new("secret".to_string()),
            proxy_router: Some(proxy_router),
            rate_limiter: None,
            plugins: hyperinfer_core::PluginPipeline::new(),
        };

        let app = Router::new()
            .route("/v1/embeddings", post(embeddings_handler))
            .with_state(state);

        let body = serde_json::json!({
            "model": "test-embed",
            "input": ["hello", "world"]
        });
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/embeddings")
            .header("Authorization", format!("Bearer {}", raw_key))
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["object"], "list");
        assert_eq!(json["data"].as_array().unwrap().len(), 2);
        assert_eq!(json["data"][0]["embedding"][0], 0.5);
        assert_eq!(json["usage"]["prompt_tokens"], 7);

        // An alias whose public name differs from the target model still routes.
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/embeddings")
            .header("Authorization", format!("Bearer {}", raw_key))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({"model": "public-embed", "input": "hi"}).to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        assert_eq!(
            status,
            StatusCode::OK,
            "alias request failed: {}",
            String::from_utf8_lossy(&bytes)
        );

        // Error mode over budget is rejected with 400 before the provider.
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/embeddings")
            .header("Authorization", format!("Bearer {}", raw_key))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "model": "test-embed",
                    "input": "x".repeat(1000),
                    "truncation": {"mode": "error", "max_tokens": 1}
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        // End mode truncates before the provider sees the input.
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/embeddings")
            .header("Authorization", format!("Bearer {}", raw_key))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({
                    "model": "test-embed",
                    "input": "x".repeat(1000),
                    "truncation": {"mode": "end", "max_tokens": 5}
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        {
            let seen = seen.lock().unwrap();
            let last = seen.last().unwrap();
            assert!(last.texts()[0].len() < 1000);
        }

        // A missing key must be rejected before any upstream call.
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/embeddings")
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({"model": "test-embed", "input": "hi"}).to_string(),
            ))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}
