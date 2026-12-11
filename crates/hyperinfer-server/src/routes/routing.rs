//! Routing configuration, config sync, and OpenAI-compatible chat completions proxy routes.

use axum::{
    extract::{Json, State},
    http::StatusCode,
    response::{
        sse::{Event as SseEvent, KeepAlive, Sse},
        IntoResponse, Response,
    },
};
use futures::StreamExt;
use hyperinfer_core::{ConfigStore, Database, UpdateRoutingConfigRequest};
use serde::Serialize;
use std::sync::Arc;

use crate::auth::RequireAdmin;
use crate::proxy;
use crate::state::AppState;

pub async fn config_sync<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
) -> impl IntoResponse {
    let config = state.config.read().await;
    Json(config.clone())
}

pub async fn get_routing_config_handler<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
) -> impl IntoResponse {
    match state.db.get_routing_config().await {
        Ok(Some(config)) => Json(config).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Routing config not found").into_response(),
        Err(e) => {
            tracing::error!("Failed to get routing config: {:?}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to get routing config",
            )
                .into_response()
        }
    }
}

pub async fn update_routing_config_handler<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    Json(req): Json<UpdateRoutingConfigRequest>,
) -> impl IntoResponse {
    match state.db.update_routing_config(req).await {
        Ok(config) => Json(config).into_response(),
        Err(e) => {
            tracing::error!("Failed to update routing config: {:?}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update routing config",
            )
                .into_response()
        }
    }
}

pub async fn get_routing_health<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
) -> impl IntoResponse {
    let deployments = state.db.list_deployments("", Some(true)).await;
    let deployment_count = match deployments {
        Ok(d) => d.len(),
        Err(_) => 0,
    };

    let config = state.db.get_routing_config().await;
    let strategy = match config {
        Ok(Some(c)) => c.strategy,
        Ok(None) => "weighted-shuffle".to_string(),
        Err(_) => "unknown".to_string(),
    };

    Json(serde_json::json!({
        "active_deployments": deployment_count,
        "strategy": strategy,
        "status": "healthy",
    }))
    .into_response()
}

pub async fn admin_get_routing_config<D: Database, C: ConfigStore>(
    state: State<AppState<D, C>>,
    _admin: RequireAdmin,
) -> impl IntoResponse {
    get_routing_config_handler(state).await
}

pub async fn admin_update_routing_config<D: Database, C: ConfigStore>(
    state: State<AppState<D, C>>,
    _admin: RequireAdmin,
    req: Json<UpdateRoutingConfigRequest>,
) -> impl IntoResponse {
    update_routing_config_handler(state, req).await
}

pub async fn admin_get_routing_health<D: Database, C: ConfigStore>(
    state: State<AppState<D, C>>,
    _admin: RequireAdmin,
) -> impl IntoResponse {
    get_routing_health(state).await
}

#[derive(Serialize)]
pub struct ProxyError {
    pub error: String,
    pub code: u16,
}

impl IntoResponse for ProxyError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self)).into_response()
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub async fn chat_completions_handler<
    D: Database + Clone + Send + Sync + 'static,
    C: ConfigStore,
>(
    State(state): State<AppState<D, C>>,
    headers: axum::http::HeaderMap,
    Json(mut request): Json<hyperinfer_core::ChatRequest>,
) -> Result<Response, ProxyError> {
    let start = std::time::Instant::now();

    let proxy_span =
        tracing::info_span!("hyperinfer.proxy.chat", otel.name = "hyperinfer.proxy.chat");

    // 1. Extract and validate API key
    let api_key = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");

    let auth = match proxy::validate_api_key(&state.db, api_key).await {
        Ok(auth) => auth,
        Err(status) => {
            return Err(ProxyError {
                error: "Invalid or missing API key".to_string(),
                code: status,
            })
        }
    };

    // 1a. Resolve and authorize model access (gateway models + legacy aliases)
    let resolved = proxy::resolve_and_authorize_model(&state.db, &request.model, &auth)
        .await
        .map_err(|(code, error)| ProxyError { error, code })?;

    // 1b. Run GatewayPlugin pre-request pipeline
    let mut metadata = std::collections::HashMap::new();
    if let Some(redaction) = state.plugins.redaction() {
        if let Some(header_val) = headers
            .get(hyperinfer_core::SKIP_REDACTION_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            if constant_time_eq(header_val.as_bytes(), redaction.skip_token().as_bytes()) {
                metadata.insert(
                    hyperinfer_core::SKIP_REDACTION_METADATA_KEY.to_string(),
                    serde_json::Value::Bool(true),
                );
            }
        }
    }
    let mut plugin_ctx = hyperinfer_core::PluginContext {
        request_id: uuid::Uuid::new_v4().to_string(),
        team_id: Some(auth.team_id.clone()),
        api_key_id: Some(auth.api_key_id.clone()),
        model: request.model.clone(),
        is_fallback: false,
        metadata,
    };
    match state
        .plugins
        .run_pre_request(&mut plugin_ctx, &mut request)
        .await
    {
        hyperinfer_core::PluginAction::Continue => {}
        hyperinfer_core::PluginAction::ShortCircuit {
            status_code,
            message,
        } => {
            return Err(ProxyError {
                error: message,
                code: status_code,
            });
        }
        hyperinfer_core::PluginAction::Respond(mut resp) => {
            state
                .plugins
                .run_post_response(&mut plugin_ctx, &mut resp)
                .await;
            return Ok(Json(resp).into_response());
        }
    }

    // 2. Enforce team RPM / TPM quotas
    let estimated_tokens: u64 = (request
        .messages
        .iter()
        .map(|m| m.content.len())
        .sum::<usize>()
        / 4)
    .max(1) as u64;
    let mut team_tpm_limit: Option<u64> = None;

    if let Ok(Some(quota)) = state.db.get_quota(&auth.team_id).await {
        if let Some(ref limiter) = state.rate_limiter {
            if quota.rpm_limit > 0 {
                match limiter
                    .check_rpm(&auth.team_id, quota.rpm_limit as u64)
                    .await
                {
                    Ok((false, _)) => {
                        return Err(ProxyError {
                            error: "Team RPM quota exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(team_id = %auth.team_id, error = %e, "RPM quota check failed");
                    }
                    Ok((true, _)) => {}
                }
            }
            if quota.tpm_limit > 0 {
                let tpm_limit = quota.tpm_limit as u64;
                team_tpm_limit = Some(tpm_limit);
                match limiter
                    .check_tpm(&auth.team_id, tpm_limit, estimated_tokens)
                    .await
                {
                    Ok(false) => {
                        return Err(ProxyError {
                            error: "Team TPM quota exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(team_id = %auth.team_id, error = %e, "TPM quota check failed");
                    }
                    Ok(true) => {}
                }
            }
        }
    }

    // Enforce per-key RPM / TPM limits
    if let Some(ref limiter) = state.rate_limiter {
        if let Some(key_rpm) = auth.rpm_limit {
            if key_rpm > 0 {
                match limiter
                    .check_rpm(&format!("key:{}", auth.api_key_id), key_rpm as u64)
                    .await
                {
                    Ok((false, _)) => {
                        return Err(ProxyError {
                            error: "API key RPM limit exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(api_key_id = %auth.api_key_id, error = %e, "Key RPM check failed");
                    }
                    Ok((true, _)) => {}
                }
            }
        }
        if let Some(key_tpm) = auth.tpm_limit {
            if key_tpm > 0 {
                match limiter
                    .check_tpm(
                        &format!("key:{}", auth.api_key_id),
                        key_tpm as u64,
                        estimated_tokens,
                    )
                    .await
                {
                    Ok(false) => {
                        return Err(ProxyError {
                            error: "API key TPM limit exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(api_key_id = %auth.api_key_id, error = %e, "Key TPM check failed");
                    }
                    Ok(true) => {}
                }
            }
        }
    }

    // 3. Load active deployments from database
    let mut deployments = state
        .db
        .list_deployments(&resolved.target_model, Some(true))
        .await
        .map_err(|e| ProxyError {
            error: format!("Failed to load deployments: {}", e),
            code: 500,
        })?;

    // Filter by gateway model's deployment_ids if specified
    if !resolved.deployment_ids.is_empty() {
        deployments.retain(|d| resolved.deployment_ids.contains(&d.id));
    }

    // Filter by provider (case-insensitive)
    if let Some(ref provider) = resolved.provider {
        deployments.retain(|d| d.provider.eq_ignore_ascii_case(provider));
    }

    if deployments.is_empty() {
        return Err(ProxyError {
            error: format!(
                "No active deployments found for model '{}'",
                resolved.target_model
            ),
            code: 404,
        });
    }

    // Use resolved target model for deployment selection
    let mut request = request;
    request.model = resolved.target_model.clone();

    // 4. Select deployment using the shared ProxyRouter
    let proxy_router = match &state.proxy_router {
        Some(r) => Arc::clone(r),
        None => Arc::new(proxy::ProxyRouter::new_in_memory().await),
    };

    let model_aliases = state.config.read().await.model_aliases.clone();
    let selected = proxy_router
        .select_deployment(
            &state.db,
            &request,
            &deployments,
            &model_aliases,
            Some(&auth),
        )
        .await
        .map_err(|e| ProxyError {
            error: format!("Routing failed: {}", e),
            code: 503,
        })?;

    // Apply deployment mutators (model override, max_tokens cap, temperature override).
    selected.mutators.apply_to_request(&mut request);

    let deployment_id = selected.deployment.id.clone();

    // 5. Streaming path (`stream: true`) via ProviderRegistry + SSE
    if request.stream == Some(true) {
        let stream = match proxy::forward_chat_stream(
            proxy_router.providers(),
            &request,
            &selected.base_url,
            &selected.api_key,
            &selected.provider,
            proxy_router.allows_localhost(),
            &selected.headers,
        )
        .await
        {
            Ok(s) => s,
            Err(code) => {
                if code == 429 {
                    proxy_router.record_quota_exhausted(&deployment_id).await;
                } else {
                    proxy_router.record_failure(&deployment_id).await;
                }
                return Err(ProxyError {
                    error: "Upstream streaming request failed".to_string(),
                    code,
                });
            }
        };

        let db = state.db.clone();
        let router_clone = Arc::clone(&proxy_router);
        let team_id = auth.team_id.clone();
        let api_key_id = auth.api_key_id.clone();
        let model_name = request.model.clone();
        let mut stream_rehydrator = plugin_ctx
            .metadata
            .remove(hyperinfer_core::REDACTION_VAULT_METADATA_KEY)
            .and_then(|v| serde_json::from_value::<hyperinfer_core::RedactionVault>(v).ok())
            .map(hyperinfer_core::StreamRehydrator::new);

        let sse_stream = async_stream::stream! {
            let mut input_tokens: u32 = 0;
            let mut output_tokens: u32 = 0;
            let mut stream = stream;
            let mut last_chunk_id = String::new();
            let mut last_chunk_model = model_name.clone();
            let mut tool_call_rehydrators: std::collections::HashMap<
                usize,
                (String, hyperinfer_core::StreamRehydrator),
            > = std::collections::HashMap::new();

            let mut stream_failed = false;
            while let Some(item) = stream.next().await {
                match item {
                    Ok(mut chunk) => {
                        if !chunk.id.is_empty() {
                            last_chunk_id = chunk.id.clone();
                        }
                        if !chunk.model.is_empty() {
                            last_chunk_model = chunk.model.clone();
                        }
                        if let Some(ref mut rehydrator) = stream_rehydrator {
                            if !chunk.delta.is_empty() {
                                chunk.delta = rehydrator.push_chunk(&chunk.delta);
                            }
                            if let Some(ref mut calls) = chunk.tool_calls {
                                for (idx, call) in calls.iter_mut().enumerate() {
                                    let entry = tool_call_rehydrators
                                        .entry(idx)
                                        .or_insert_with(|| {
                                            (
                                                call.id.clone(),
                                                hyperinfer_core::StreamRehydrator::new(
                                                    rehydrator.vault().clone(),
                                                ),
                                            )
                                        });
                                    if !call.id.is_empty() && entry.0.is_empty() {
                                        entry.0 = call.id.clone();
                                    }
                                    if !call.arguments.is_empty() {
                                        call.arguments = entry.1.push_chunk(&call.arguments);
                                    }
                                    if chunk.finish_reason.is_some() {
                                        let tc_tail = entry.1.flush();
                                        if !tc_tail.is_empty() {
                                            call.arguments.push_str(&tc_tail);
                                        }
                                    }
                                }
                            }
                            if chunk.finish_reason.is_some() {
                                let tail = rehydrator.flush();
                                if !tail.is_empty() {
                                    chunk.delta.push_str(&tail);
                                }
                            }
                        }
                        if let Some(ref usage) = chunk.usage {
                            input_tokens = usage.input_tokens;
                            output_tokens = usage.output_tokens;
                        }
                        if let Ok(json) = serde_json::to_string(&chunk) {
                            yield Ok::<SseEvent, std::convert::Infallible>(SseEvent::default().data(json));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Error in upstream SSE chunk");
                        router_clone.record_failure(&deployment_id).await;
                        stream_failed = true;
                        break;
                    }
                }
            }

            if stream_failed {
                yield Ok::<SseEvent, std::convert::Infallible>(
                    SseEvent::default()
                        .event("error")
                        .data("Upstream streaming request failed"),
                );
                return;
            }

            if let Some(ref mut rehydrator) = stream_rehydrator {
                let tail = rehydrator.flush();
                let mut flushed_calls = Vec::new();
                for (id, tc_rehydrator) in tool_call_rehydrators.values_mut() {
                    let tc_tail = tc_rehydrator.flush();
                    if !tc_tail.is_empty() {
                        flushed_calls.push(hyperinfer_core::ToolCall {
                            id: id.clone(),
                            name: String::new(),
                            arguments: tc_tail,
                        });
                    }
                }
                if !tail.is_empty() || !flushed_calls.is_empty() {
                    let final_chunk = hyperinfer_core::ChatChunk {
                        id: last_chunk_id.clone(),
                        model: last_chunk_model.clone(),
                        delta: tail,
                        finish_reason: None,
                        usage: None,
                        tool_calls: if flushed_calls.is_empty() {
                            None
                        } else {
                            Some(flushed_calls)
                        },
                    };
                    if let Ok(json) = serde_json::to_string(&final_chunk) {
                        yield Ok::<SseEvent, std::convert::Infallible>(SseEvent::default().data(json));
                    }
                }
            }

            // Record telemetry span attributes for streaming
            crate::telemetry::record_proxy_span_attributes(
                &proxy_span,
                &crate::telemetry::ProxySpanAttributes {
                    provider: &selected.provider.to_string(),
                    request_model: &model_name,
                    response_model: Some(last_chunk_model.as_str()),
                    operation: "chat",
                    team_id: &team_id,
                    api_key_id: &api_key_id,
                    deployment_id: &deployment_id,
                    is_fallback: false,
                    input_tokens,
                    output_tokens,
                    response_id: Some(last_chunk_id.as_str()),
                    finish_reason: None,
                    input_preview: None,
                    output_preview: None,
                },
                state.plugins.redaction().as_deref(),
            );

            yield Ok::<SseEvent, std::convert::Infallible>(SseEvent::default().data("[DONE]"));

            let elapsed_ms = start.elapsed().as_millis() as i64;
            let total_tokens = (input_tokens + output_tokens) as u64;
            router_clone
                .record_success(&deployment_id, elapsed_ms as f64, total_tokens)
                .await;
            let _ = db
                .record_usage(
                    &team_id,
                    &api_key_id,
                    &model_name,
                    input_tokens as i32,
                    output_tokens as i32,
                    elapsed_ms,
                )
                .await;

            // Charge weighted cost to API key
            let cost_cents = hyperinfer_core::CostCalculator::with_defaults()
                .calculate_cost_cents_ceil(
                    &model_name,
                    &hyperinfer_core::WeightedUsage {
                        input_tokens: input_tokens as u64,
                        cached_input_tokens: 0,
                        output_tokens: output_tokens as u64,
                        reasoning_tokens: 0,
                    },
                );
            if cost_cents > 0 {
                if let Err(e) = db.record_api_key_spend(&api_key_id, cost_cents).await {
                    tracing::warn!(
                        api_key_id = %api_key_id,
                        cost_cents,
                        error = ?e,
                        "Failed to record streaming API key spend"
                    );
                }
            }
        };

        return Ok(Sse::new(sse_stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }

    // 6. Non-streaming path via ProviderRegistry
    let mut response = match proxy::forward_chat(
        proxy_router.providers(),
        &request,
        &selected.base_url,
        &selected.api_key,
        &selected.provider,
        proxy_router.allows_localhost(),
        &selected.headers,
    )
    .await
    {
        Ok(resp) => resp,
        Err(code) => {
            if code == 429 {
                proxy_router.record_quota_exhausted(&deployment_id).await;
            } else {
                proxy_router.record_failure(&deployment_id).await;
            }
            state
                .plugins
                .run_on_error(
                    &mut plugin_ctx,
                    &format!("Upstream request failed ({code})"),
                )
                .await;
            return Err(ProxyError {
                error: "Upstream request failed".to_string(),
                code,
            });
        }
    };

    state
        .plugins
        .run_post_response(&mut plugin_ctx, &mut response)
        .await;

    // Record telemetry span attributes
    crate::telemetry::record_proxy_span_attributes(
        &proxy_span,
        &crate::telemetry::ProxySpanAttributes {
            provider: &selected.provider.to_string(),
            request_model: &request.model,
            response_model: Some(&response.model),
            operation: "chat",
            team_id: &auth.team_id,
            api_key_id: &auth.api_key_id,
            deployment_id: &deployment_id,
            is_fallback: false,
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
            response_id: Some(&response.id),
            finish_reason: response
                .choices
                .first()
                .and_then(|c| c.finish_reason.as_deref()),
            input_preview: None,
            output_preview: None,
        },
        state.plugins.redaction().as_deref(),
    );

    let elapsed_ms = start.elapsed().as_millis() as i64;
    let total_tokens = (response.usage.input_tokens + response.usage.output_tokens) as u64;
    proxy_router
        .record_success(&deployment_id, elapsed_ms as f64, total_tokens)
        .await;

    if let (Some(ref limiter), Some(tpm_limit)) = (&state.rate_limiter, team_tpm_limit) {
        if total_tokens > estimated_tokens {
            if let Err(e) = limiter
                .check_tpm(&auth.team_id, tpm_limit, total_tokens - estimated_tokens)
                .await
            {
                tracing::warn!(team_id = %auth.team_id, error = %e, "Post-response TPM accounting failed");
            }
        }
    }

    if let Err(e) = state
        .db
        .record_usage(
            &auth.team_id,
            &auth.api_key_id,
            &request.model,
            response.usage.input_tokens as i32,
            response.usage.output_tokens as i32,
            elapsed_ms,
        )
        .await
    {
        tracing::warn!(error = ?e, "Failed to record proxy usage log");
    }

    // Charge weighted cost to API key
    let cost_cents = hyperinfer_core::CostCalculator::with_defaults().calculate_cost_cents_ceil(
        &request.model,
        &hyperinfer_core::WeightedUsage {
            input_tokens: response.usage.input_tokens as u64,
            cached_input_tokens: 0,
            output_tokens: response.usage.output_tokens as u64,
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
                "Failed to record API key spend"
            );
        }
    }

    Ok(Json(response).into_response())
}
